//! Connector SDK and built-in backup destinations.
//!
//! Adding a provider means implementing [`Connector`] and registering one
//! instance in [`ConnectorRegistry::with_builtins`]. The service, CLI and UI
//! only talk to the trait and never contain provider-specific branching.

mod error;
mod providers;
mod registry;
mod types;
mod vault;

pub use error::ConnectorError;
pub use providers::{google_has_bundled_client, GoogleDriveConnector, LocalFolderConnector};
pub use registry::ConnectorRegistry;
pub use types::{
    AuthEvent, CancelFlag, Connector, ConnectorDescriptor, ConnectorIcon, ConnectorStatus,
    TransferProgress, UploadReceipt, UploadRequest,
};
pub use vault::{KeyringVault, MemoryVault, SecretVault};

pub const GOOGLE_DRIVE_ID: &str = "google-drive";
pub const LOCAL_FOLDER_ID: &str = "local-folder";
pub const ONEDRIVE_ID: &str = "onedrive";
pub const DROPBOX_ID: &str = "dropbox";
