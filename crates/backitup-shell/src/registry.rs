//! Per-user (HKCU) registration of the Explorer verbs. No elevation required.

use std::path::Path;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows_core::HSTRING;

use crate::{CLSID_TEXT, VERB_ADD_EXCLUSION, VERB_ADD_INCLUSION, VERB_COMPRESS, VERB_DECOMPRESS};

/// The one entry in the right-click menu; the verbs are its submenu.
const MENU_KEY: &str = r"Software\Classes\AllFilesystemObjects\shell\BackItUp";

const VERBS: [(&str, &str); 4] = [
    (VERB_ADD_INCLUSION, "Add to backup"),
    (VERB_ADD_EXCLUSION, "Exclude from backup"),
    (VERB_COMPRESS, "Compress"),
    (VERB_DECOMPRESS, "Extract here"),
];

/// Windows shows "Extract here" only when this matches.
const ARCHIVES_ONLY: &str = "System.FileExtension:=.zip OR System.FileExtension:=.zst OR \
                             System.FileExtension:=.zstd OR System.FileExtension:=.age";

/// Separate entries made by version 0.2.0 and earlier.
const EARLIER_VERBS: [&str; 4] = [
    "BackItUp.AddToInclusion",
    "BackItUp.AddToExclusion",
    "BackItUp.Compress",
    "BackItUp.Decompress",
];

fn verb_key(verb: &str) -> String {
    format!(r"{MENU_KEY}\shell\{verb}")
}

fn earlier_verb_key(verb: &str) -> String {
    format!(r"Software\Classes\AllFilesystemObjects\shell\{verb}")
}

fn clsid_key() -> String {
    format!(r"Software\Classes\CLSID\{CLSID_TEXT}")
}

/// Every `(key, value name, data)` that `install` writes; "" is the default value.
fn plan(exe: &str) -> Vec<(String, &'static str, String)> {
    let mut values = vec![
        (clsid_key(), "", "BackItUp Explorer commands".to_string()),
        (
            format!(r"{}\LocalServer32", clsid_key()),
            "",
            format!("\"{exe}\""),
        ),
        (MENU_KEY.to_string(), "MUIVerb", "BackItUp".to_string()),
        (MENU_KEY.to_string(), "Icon", format!("\"{exe}\",0")),
        // Empty: the entries are the keys under this one's `shell`.
        (MENU_KEY.to_string(), "SubCommands", String::new()),
        (
            MENU_KEY.to_string(),
            "MultiSelectModel",
            "Player".to_string(),
        ),
    ];
    for (verb, label) in VERBS {
        let key = verb_key(verb);
        values.push((key.clone(), "MUIVerb", label.to_string()));
        values.push((key.clone(), "MultiSelectModel", "Player".to_string()));
        values.push((key.clone(), "NeverDefault", String::new()));
        if verb == VERB_DECOMPRESS {
            values.push((key.clone(), "AppliesTo", ARCHIVES_ONLY.to_string()));
        }
        values.push((
            format!(r"{key}\command"),
            "DelegateExecute",
            CLSID_TEXT.to_string(),
        ));
    }
    values
}

fn check(status: WIN32_ERROR, what: &str) -> Result<(), String> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("{what} failed (Windows error {})", status.0))
    }
}

fn set_string(path: &str, name: &str, data: &str) -> Result<(), String> {
    let bytes: Vec<u8> = data
        .encode_utf16()
        .chain(std::iter::once(0))
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut key = HKEY::default();
    // SAFETY: the out-pointer is valid and the opened key is closed below.
    unsafe {
        check(
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            ),
            "Creating a registry key",
        )?;
        let written = RegSetValueExW(key, &HSTRING::from(name), None, REG_SZ, Some(&bytes));
        let _ = RegCloseKey(key);
        check(written, "Writing a registry value")
    }
}

pub(crate) fn install(exe: &Path) -> Result<(), String> {
    let exe = std::path::absolute(exe).map_err(|err| err.to_string())?;
    for verb in EARLIER_VERBS {
        delete_tree(&earlier_verb_key(verb))?;
    }
    for (key, name, data) in plan(&exe.to_string_lossy()) {
        set_string(&key, name, &data)?;
    }
    Ok(())
}

fn delete_tree(key: &str) -> Result<(), String> {
    // SAFETY: deletes only the subtrees this module creates.
    let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key)) };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    check(status, "Removing a registry key")
}

pub(crate) fn uninstall() -> Result<(), String> {
    for verb in EARLIER_VERBS {
        delete_tree(&earlier_verb_key(verb))?;
    }
    delete_tree(MENU_KEY)?;
    delete_tree(&clsid_key())
}

pub(crate) fn installed() -> Result<bool, String> {
    let mut key = HKEY::default();
    let path = format!(r"{}\LocalServer32", clsid_key());
    // SAFETY: the out-pointer is valid and an opened key is closed.
    unsafe {
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(path.as_str()),
            None,
            KEY_READ,
            &mut key,
        );
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        check(status, "Reading the registry")?;
        let _ = RegCloseKey(key);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_registers_every_verb_with_delegate_execute() {
        let plan = plan(r"C:\Program Files\BackItUp\backitup.exe");
        assert!(plan
            .iter()
            .any(|(key, name, _)| key == MENU_KEY && *name == "SubCommands"));
        // Only "Extract here" is limited to archives.
        let limited: Vec<_> = plan
            .iter()
            .filter(|(_, name, _)| *name == "AppliesTo")
            .collect();
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].0, verb_key(VERB_DECOMPRESS));
        for (verb, _) in VERBS {
            let command = format!(r"{}\command", verb_key(verb));
            assert!(plan.iter().any(|(key, name, data)| key == &command
                && *name == "DelegateExecute"
                && data == CLSID_TEXT));
        }
        // The path is quoted and COM appends -Embedding itself.
        assert!(plan
            .iter()
            .any(|(key, _, data)| key.ends_with("LocalServer32")
                && data == "\"C:\\Program Files\\BackItUp\\backitup.exe\""));
    }
}
