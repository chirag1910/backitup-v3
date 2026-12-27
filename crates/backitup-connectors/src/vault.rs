use crate::ConnectorError;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Secret storage abstraction. Connectors ask for their own named entry;
/// non-secret configuration remains in SQLite.
pub trait SecretVault: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>, ConnectorError>;
    fn set(&self, key: &str, secret: &str) -> Result<(), ConnectorError>;
    fn delete(&self, key: &str) -> Result<(), ConnectorError>;
}

/// In-memory vault for tests and ephemeral sessions.
#[derive(Clone, Default)]
pub struct MemoryVault {
    entries: Arc<Mutex<HashMap<String, String>>>,
}

impl MemoryVault {
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretVault for MemoryVault {
    fn get(&self, key: &str) -> Result<Option<String>, ConnectorError> {
        Ok(self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned())
    }

    fn set(&self, key: &str, secret: &str) -> Result<(), ConnectorError> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), secret.to_string());
        Ok(())
    }

    fn delete(&self, key: &str) -> Result<(), ConnectorError> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
        Ok(())
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::*;

    /// Windows Credential Manager-backed vault. Secrets are stored as generic
    /// credentials scoped to this application and a connector key.
    #[derive(Clone, Copy, Default)]
    pub struct KeyringVault;

    impl KeyringVault {
        const SERVICE: &'static str = "BackItUp";

        fn entry(key: &str) -> Result<keyring::Entry, ConnectorError> {
            keyring::Entry::new(Self::SERVICE, key)
                .map_err(|err| ConnectorError::Vault(err.to_string()))
        }
    }

    impl SecretVault for KeyringVault {
        fn get(&self, key: &str) -> Result<Option<String>, ConnectorError> {
            match Self::entry(key)?.get_password() {
                Ok(secret) => Ok(Some(secret)),
                Err(keyring::Error::NoEntry) => Ok(None),
                Err(err) => Err(ConnectorError::Vault(err.to_string())),
            }
        }

        fn set(&self, key: &str, secret: &str) -> Result<(), ConnectorError> {
            Self::entry(key)?
                .set_password(secret)
                .map_err(|err| ConnectorError::Vault(err.to_string()))
        }

        fn delete(&self, key: &str) -> Result<(), ConnectorError> {
            match Self::entry(key)?.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(err) => Err(ConnectorError::Vault(err.to_string())),
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub use platform::KeyringVault;

#[cfg(not(target_os = "windows"))]
pub type KeyringVault = MemoryVault;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_vault_round_trip() {
        let vault = MemoryVault::new();
        assert_eq!(vault.get("x").unwrap(), None);
        vault.set("x", "top-secret").unwrap();
        assert_eq!(vault.get("x").unwrap().as_deref(), Some("top-secret"));
        vault.delete("x").unwrap();
        assert_eq!(vault.get("x").unwrap(), None);
        vault.delete("missing").unwrap();
    }
}
