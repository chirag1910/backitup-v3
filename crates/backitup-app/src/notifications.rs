//! Native desktop notifications used by both the windowed app and the
//! unattended command-line entry point.

/// AppUserModelID shared with the installer-created Start Menu shortcut.
pub const APP_USER_MODEL_ID: &str = "BackItUp";

fn concise(body: &str) -> String {
    let compact = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut result: String = compact.chars().take(300).collect();
    if compact.chars().count() > 300 {
        result.push('…');
    }
    result
}

/// Show a best-effort native notification. Notification failures must never
/// change the outcome of a backup or upload, so errors are deliberately
/// ignored (the operation's own toast/history remains authoritative).
pub fn show(title: &str, body: &str) {
    // Automated tests and headless diagnostics can opt out without changing
    // the user's saved notification preference.
    if std::env::var_os("BACKITUP_DISABLE_NOTIFICATIONS").is_some() {
        return;
    }
    let mut notification = notify_rust::Notification::new();
    notification
        .summary(title)
        .body(&concise(body))
        .timeout(notify_rust::Timeout::Milliseconds(8000));
    #[cfg(windows)]
    {
        let _ = crate::platform::set_process_app_user_model_id(APP_USER_MODEL_ID);
        notification.app_id(APP_USER_MODEL_ID);
    }
    let _ = notification.show();
}

#[cfg(test)]
mod tests {
    use super::concise;

    #[test]
    fn notification_body_is_compacted_and_bounded() {
        assert_eq!(concise("  backup\n completed  "), "backup completed");
        let long = "x".repeat(400);
        let short = concise(&long);
        assert_eq!(short.chars().count(), 301);
        assert!(short.ends_with('…'));
    }
}
