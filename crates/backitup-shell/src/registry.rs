//! Per-user (HKCU) registration of the Explorer verbs. No elevation required.

use std::path::Path;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows_core::HSTRING;

use crate::{CLSID_TEXT, VERB_ADD_EXCLUSION, VERB_ADD_INCLUSION, VERB_COMPRESS, VERB_DECOMPRESS};

const VERBS: [(&str, &str); 4] = [
    (VERB_ADD_INCLUSION, "BackItUp: add to backup"),
    (VERB_ADD_EXCLUSION, "BackItUp: exclude from backup"),
    (VERB_COMPRESS, "BackItUp: compress now"),
    (VERB_DECOMPRESS, "BackItUp: decompress here"),
];

fn verb_key(verb: &str) -> String {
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
    ];
    for (verb, label) in VERBS {
        let key = verb_key(verb);
        values.push((key.clone(), "MUIVerb", label.to_string()));
        values.push((key.clone(), "Icon", format!("\"{exe}\",0")));
        values.push((key.clone(), "MultiSelectModel", "Player".to_string()));
        values.push((key.clone(), "NeverDefault", String::new()));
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
    for (key, name, data) in plan(&exe.to_string_lossy()) {
        set_string(&key, name, &data)?;
    }
    Ok(())
}

pub(crate) fn uninstall() -> Result<(), String> {
    let keys = VERBS
        .iter()
        .map(|(verb, _)| verb_key(verb))
        .chain(std::iter::once(clsid_key()));
    for key in keys {
        // SAFETY: deletes only the subtrees this module creates.
        let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(key.as_str())) };
        if status != ERROR_FILE_NOT_FOUND {
            check(status, "Removing a registry key")?;
        }
    }
    Ok(())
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
