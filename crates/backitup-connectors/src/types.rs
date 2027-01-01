use crate::ConnectorError;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConnectorIcon {
    LocalFolder,
    GoogleDrive,
    OneDrive,
    Dropbox,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnectorDescriptor {
    pub id: &'static str,
    pub name: &'static str,
    pub tagline: &'static str,
    pub description: &'static str,
    pub icon: ConnectorIcon,
    /// False for roadmap entries that are shown in the UI but cannot run yet.
    pub available: bool,
    /// True when setup opens a browser for OAuth.
    pub interactive_auth: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ConnectorStatus {
    pub configured: bool,
    pub connected: bool,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct UploadRequest {
    pub source: PathBuf,
    pub remote_name: String,
    /// Non-secret settings. Secrets live in the OS credential vault.
    pub settings: serde_json::Value,
    /// The file this one takes the place of, as a receipt named it. Where
    /// copies are files of their own, it is removed once this one is there.
    pub replaces: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UploadReceipt {
    pub remote_id: Option<String>,
    pub remote_url: Option<String>,
    pub bytes_sent: u64,
    pub sha256: Option<String>,
    pub provider_message: Option<String>,
}

#[derive(Clone, Debug)]
pub struct TransferProgress {
    pub phase: &'static str,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current_file: Option<String>,
    pub message: Option<String>,
}

impl TransferProgress {
    pub fn fraction(&self) -> f32 {
        if self.bytes_total == 0 {
            return if self.phase == "Finishing" || self.phase == "Verifying" {
                1.0
            } else {
                0.0
            };
        }
        (self.bytes_done as f64 / self.bytes_total as f64).clamp(0.0, 1.0) as f32
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthEvent {
    OpeningBrowser,
    WaitingForCallback,
    ExchangingCode,
    Completed,
}

impl AuthEvent {
    pub fn message(&self) -> &'static str {
        match self {
            Self::OpeningBrowser => "Opening your browser…",
            Self::WaitingForCallback => "Waiting for you to sign in…",
            Self::ExchangingCode => "Securing your BackItUp connection…",
            Self::Completed => "Connected.",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn new() -> Self {
        Self::default()
    }

    /// A flag that follows a switch owned by someone else.
    pub fn linked(switch: Arc<AtomicBool>) -> Self {
        Self(switch)
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    pub fn checkpoint(&self) -> Result<(), ConnectorError> {
        if self.is_cancelled() {
            Err(ConnectorError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// A backup destination. Implementations must be thread-safe because uploads
/// run on background threads in both the CLI and the desktop app.
pub trait Connector: Send + Sync {
    fn descriptor(&self) -> ConnectorDescriptor;
    /// Describes configuration state without ever returning secret material.
    fn status(&self, settings: &serde_json::Value, enabled: bool) -> ConnectorStatus;
    /// Validate/save non-secret settings and, for OAuth providers, perform
    /// interactive authorization. Returns the settings safe for SQLite.
    fn connect(
        &self,
        settings: &serde_json::Value,
        progress: &mut dyn FnMut(AuthEvent),
    ) -> Result<serde_json::Value, ConnectorError>;
    /// Signed-in account to record with each upload, if the provider has one.
    fn account_label(&self) -> Option<String> {
        None
    }
    /// Whether a copy made earlier is still at the destination. Providers that
    /// cannot tell say it is.
    fn still_there(
        &self,
        _settings: &serde_json::Value,
        _remote_id: &str,
    ) -> Result<bool, ConnectorError> {
        Ok(true)
    }
    /// Verify access without changing configuration.
    fn test(&self, settings: &serde_json::Value) -> Result<String, ConnectorError>;
    fn upload(
        &self,
        request: &UploadRequest,
        cancel: &CancelFlag,
        progress: Arc<dyn Fn(TransferProgress) + Send + Sync>,
    ) -> Result<UploadReceipt, ConnectorError>;
    /// Remove cached credentials. Non-secret configuration is left intact.
    fn disconnect(&self, settings: &serde_json::Value) -> Result<(), ConnectorError>;
}
