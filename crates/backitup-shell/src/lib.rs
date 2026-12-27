//! Windows Explorer integration: classic shell verbs served by an out-of-process
//! COM `IExecuteCommand` server (no DLL is loaded into Explorer), and the request
//! spool that hands the whole selection to the desktop front end.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[cfg(windows)]
mod com;
#[cfg(windows)]
mod registry;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShellAction {
    AddInclusion,
    AddExclusion,
    Compress,
    Decompress,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShellRequest {
    pub id: String,
    pub action: ShellAction,
    pub paths: Vec<PathBuf>,
    pub created_at_ms: i64,
}

/// Registry verb key names. `IInitializeCommand` reports them back to us.
/// Windows lists a submenu in key name order, hence the numbers.
pub const VERB_ADD_INCLUSION: &str = "BackItUp.1.AddToInclusion";
pub const VERB_ADD_EXCLUSION: &str = "BackItUp.2.AddToExclusion";
pub const VERB_COMPRESS: &str = "BackItUp.3.Compress";
pub const VERB_DECOMPRESS: &str = "BackItUp.4.Decompress";

const CLSID_TEXT: &str = "{7C3B9E52-4A1D-4F6B-9B2E-8D51C0A7E3F4}";
const SPOOL_DIR: &str = "shell-requests";

pub fn shell_clsid() -> &'static str {
    CLSID_TEXT
}

pub fn action_for_verb(verb: &str) -> Option<ShellAction> {
    [
        (VERB_ADD_INCLUSION, ShellAction::AddInclusion),
        (VERB_ADD_EXCLUSION, ShellAction::AddExclusion),
        (VERB_COMPRESS, ShellAction::Compress),
        (VERB_DECOMPRESS, ShellAction::Decompress),
    ]
    .into_iter()
    .find(|(name, _)| name.eq_ignore_ascii_case(verb))
    .map(|(_, action)| action)
}

/// Atomically publish one request into the spool directory.
pub fn write_request(
    data_dir: &Path,
    action: ShellAction,
    paths: Vec<PathBuf>,
) -> std::io::Result<ShellRequest> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let request = ShellRequest {
        id: format!("{:020}-{}", now.as_nanos(), std::process::id()),
        action,
        paths,
        created_at_ms: i64::try_from(now.as_millis()).unwrap_or(i64::MAX),
    };
    let dir = data_dir.join(SPOOL_DIR);
    fs::create_dir_all(&dir)?;
    let temp = dir.join(format!("{}.tmp", request.id));
    fs::write(&temp, serde_json::to_vec(&request)?)?;
    fs::rename(&temp, dir.join(format!("{}.json", request.id)))?;
    Ok(request)
}

/// Read and remove all complete pending requests, oldest first. Malformed files
/// are removed and ignored.
pub fn take_pending_requests(data_dir: &Path) -> Vec<ShellRequest> {
    let Ok(entries) = fs::read_dir(data_dir.join(SPOOL_DIR)) else {
        return Vec::new();
    };
    let mut requests = Vec::new();
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        // Only act on a request we could consume, so it can never repeat.
        if fs::remove_file(&path).is_err() {
            continue;
        }
        if let Ok(request) = serde_json::from_slice::<ShellRequest>(&bytes) {
            requests.push(request);
        }
    }
    requests.sort_by(|a, b| (a.created_at_ms, &a.id).cmp(&(b.created_at_ms, &b.id)));
    requests
}

/// Serve one Explorer invocation (`backitup.exe -Embedding`). Returns 0 on a
/// normal COM shutdown and nonzero when the server could not start.
pub fn run_embedding(data_dir: &Path, gui_exe: &Path) -> i32 {
    #[cfg(windows)]
    {
        com::serve(data_dir, gui_exe)
    }
    #[cfg(not(windows))]
    {
        let _ = (data_dir, gui_exe);
        1
    }
}

/// Register the four verbs for the current user.
pub fn install_shell_integration(exe: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        registry::install(exe)
    }
    #[cfg(not(windows))]
    {
        let _ = exe;
        Err("Explorer integration is only available on Windows".into())
    }
}

/// Remove the per-user registration. Succeeds when nothing is registered.
pub fn uninstall_shell_integration() -> Result<(), String> {
    #[cfg(windows)]
    {
        registry::uninstall()
    }
    #[cfg(not(windows))]
    {
        Err("Explorer integration is only available on Windows".into())
    }
}

pub fn shell_integration_installed() -> Result<bool, String> {
    #[cfg(windows)]
    {
        registry::installed()
    }
    #[cfg(not(windows))]
    {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("backitup-shell-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn verbs_map_to_actions() {
        assert_eq!(
            action_for_verb(VERB_ADD_INCLUSION),
            Some(ShellAction::AddInclusion)
        );
        assert_eq!(
            action_for_verb(VERB_ADD_EXCLUSION),
            Some(ShellAction::AddExclusion)
        );
        assert_eq!(
            action_for_verb("backitup.3.compress"),
            Some(ShellAction::Compress)
        );
        assert_eq!(
            action_for_verb(VERB_DECOMPRESS),
            Some(ShellAction::Decompress)
        );
        assert_eq!(action_for_verb("open"), None);
    }

    #[test]
    fn requests_round_trip_once_and_ignore_junk() {
        let dir = scratch("spool");
        assert!(take_pending_requests(&dir).is_empty());
        let paths = vec![PathBuf::from(r"C:\a b\ü.txt"), PathBuf::from(r"C:\folder")];
        write_request(&dir, ShellAction::Compress, paths.clone()).unwrap();
        fs::write(dir.join(SPOOL_DIR).join("bad.json"), b"{nope").unwrap();
        fs::write(dir.join(SPOOL_DIR).join("partial.tmp"), b"{").unwrap();

        let taken = take_pending_requests(&dir);
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].action, ShellAction::Compress);
        assert_eq!(taken[0].paths, paths);
        assert!(take_pending_requests(&dir).is_empty());
        assert!(!dir.join(SPOOL_DIR).join("bad.json").exists());
        assert!(dir.join(SPOOL_DIR).join("partial.tmp").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn requests_are_returned_oldest_first() {
        let dir = scratch("order");
        let spool = dir.join(SPOOL_DIR);
        fs::create_dir_all(&spool).unwrap();
        for (name, created_at_ms) in [("a", 20), ("b", 10)] {
            let request = ShellRequest {
                id: name.into(),
                action: ShellAction::AddInclusion,
                paths: Vec::new(),
                created_at_ms,
            };
            fs::write(
                spool.join(format!("{name}.json")),
                serde_json::to_vec(&request).unwrap(),
            )
            .unwrap();
        }
        let ids: Vec<_> = take_pending_requests(&dir)
            .into_iter()
            .map(|request| request.id)
            .collect();
        assert_eq!(ids, ["b", "a"]);
        fs::remove_dir_all(dir).unwrap();
    }
}
