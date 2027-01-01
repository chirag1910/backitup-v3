use crate::types::{Connector, ConnectorDescriptor, ConnectorIcon};
use crate::vault::SecretVault;
use crate::{
    ConnectorError, GoogleDriveConnector, LocalFolderConnector, OneDriveConnector, DROPBOX_ID,
    ONEDRIVE_ENABLED, ONEDRIVE_ID,
};
use std::sync::Arc;

struct Entry {
    descriptor: ConnectorDescriptor,
    connector: Option<Arc<dyn Connector>>,
}

/// Provider-neutral lookup used by the service, CLI and UI.
#[derive(Default)]
pub struct ConnectorRegistry {
    entries: Vec<Entry>,
}

impl ConnectorRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register or replace a connector implementation. This is the single
    /// extension point for new providers and for mock connectors in tests.
    pub fn register(&mut self, connector: Arc<dyn Connector>) {
        let descriptor = connector.descriptor();
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| entry.descriptor.id == descriptor.id)
        {
            existing.descriptor = descriptor;
            existing.connector = Some(connector);
        } else {
            self.entries.push(Entry {
                descriptor,
                connector: Some(connector),
            });
        }
    }

    pub fn with_builtins(vault: Arc<dyn SecretVault>) -> Result<Self, ConnectorError> {
        let mut registry = Self::new();
        registry.register(Arc::new(LocalFolderConnector::new()));
        registry.register(Arc::new(GoogleDriveConnector::new(vault.clone())?));
        if ONEDRIVE_ENABLED {
            registry.register(Arc::new(OneDriveConnector::new(vault)?));
        } else {
            registry.entries.push(Entry {
                descriptor: ConnectorDescriptor {
                    id: ONEDRIVE_ID,
                    name: "OneDrive",
                    tagline: "Not available yet.",
                    description: "Waits for a Microsoft app registration.",
                    icon: ConnectorIcon::OneDrive,
                    available: false,
                    interactive_auth: true,
                },
                connector: None,
            });
        }
        // Roadmap entries make the provider architecture visible in one place.
        // Adding a real provider means implementing Connector, registering it
        // above, and replacing its planned descriptor here.
        registry.entries.push(Entry {
            descriptor: ConnectorDescriptor {
                id: DROPBOX_ID,
                name: "Dropbox",
                tagline: "Dropbox app-folder upload sessions.",
                description: "Planned connector. Dropbox can use the same connector trait and chunked upload session pattern.",
                icon: ConnectorIcon::Dropbox,
                available: false,
                interactive_auth: true,
            },
            connector: None,
        });
        Ok(registry)
    }

    pub fn list(&self) -> Vec<ConnectorDescriptor> {
        self.entries
            .iter()
            .map(|entry| entry.descriptor.clone())
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Connector>> {
        self.entries
            .iter()
            .find(|entry| entry.descriptor.id == id)
            .and_then(|entry| entry.connector.clone())
    }

    pub fn descriptor(&self, id: &str) -> Option<ConnectorDescriptor> {
        self.entries
            .iter()
            .find(|entry| entry.descriptor.id == id)
            .map(|entry| entry.descriptor.clone())
    }

    pub fn available_ids(&self) -> Vec<&'static str> {
        let mut ids: Vec<&'static str> = self
            .entries
            .iter()
            .filter(|entry| entry.connector.is_some())
            .map(|entry| entry.descriptor.id)
            .collect();
        ids.sort_unstable();
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        AuthEvent, CancelFlag, ConnectorStatus, TransferProgress, UploadReceipt, UploadRequest,
    };
    use crate::MemoryVault;
    use crate::{GOOGLE_DRIVE_ID, LOCAL_FOLDER_ID};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockConnector {
        calls: Arc<AtomicUsize>,
    }

    impl Connector for MockConnector {
        fn descriptor(&self) -> ConnectorDescriptor {
            ConnectorDescriptor {
                id: "mock-cloud",
                name: "Mock cloud",
                tagline: "test",
                description: "test connector",
                icon: ConnectorIcon::Dropbox,
                available: true,
                interactive_auth: false,
            }
        }
        fn status(&self, _settings: &serde_json::Value, _enabled: bool) -> ConnectorStatus {
            ConnectorStatus {
                configured: true,
                connected: true,
                detail: "mock".into(),
            }
        }
        fn connect(
            &self,
            settings: &serde_json::Value,
            _progress: &mut dyn FnMut(AuthEvent),
        ) -> Result<serde_json::Value, ConnectorError> {
            Ok(settings.clone())
        }
        fn test(&self, _settings: &serde_json::Value) -> Result<String, ConnectorError> {
            Ok("mock ok".into())
        }
        fn upload(
            &self,
            _request: &UploadRequest,
            _cancel: &CancelFlag,
            _progress: Arc<dyn Fn(TransferProgress) + Send + Sync>,
        ) -> Result<UploadReceipt, ConnectorError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(UploadReceipt::default())
        }
        fn disconnect(&self, _settings: &serde_json::Value) -> Result<(), ConnectorError> {
            Ok(())
        }
    }

    #[test]
    fn builtins_expose_available_and_planned_providers() {
        let registry = ConnectorRegistry::with_builtins(Arc::new(MemoryVault::new())).unwrap();
        let descriptors = registry.list();
        assert_eq!(descriptors.len(), 4);
        let ids: Vec<_> = descriptors.iter().map(|d| d.id).collect();
        assert!(ids.contains(&LOCAL_FOLDER_ID));
        assert!(ids.contains(&GOOGLE_DRIVE_ID));
        assert!(ids.contains(&ONEDRIVE_ID));
        assert!(ids.contains(&DROPBOX_ID));
        assert!(registry.get(LOCAL_FOLDER_ID).is_some());
        assert!(registry.get(GOOGLE_DRIVE_ID).is_some());
        assert!(registry.get(ONEDRIVE_ID).is_none(), "switched off");
        assert!(registry.get(DROPBOX_ID).is_none());
        assert!(registry.get("missing").is_none());
        assert_eq!(
            registry.available_ids(),
            vec![GOOGLE_DRIVE_ID, LOCAL_FOLDER_ID]
        );
        assert_eq!(
            registry.descriptor(LOCAL_FOLDER_ID).unwrap().id,
            LOCAL_FOLDER_ID
        );
        assert!(registry.descriptor("missing").is_none());
    }

    #[test]
    fn a_new_provider_only_needs_registration() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut registry = ConnectorRegistry::new();
        registry.register(Arc::new(MockConnector {
            calls: Arc::clone(&calls),
        }));
        let connector = registry.get("mock-cloud").unwrap();
        assert_eq!(connector.descriptor().name, "Mock cloud");
        assert_eq!(connector.test(&serde_json::json!({})).unwrap(), "mock ok");
        let request = UploadRequest {
            source: "backup.zip".into(),
            remote_name: "backup.zip".into(),
            settings: serde_json::json!({}),
            replaces: None,
        };
        connector
            .upload(&request, &CancelFlag::new(), Arc::new(|_| {}))
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Registering the same id replaces the implementation, not duplicates it.
        registry.register(Arc::new(MockConnector {
            calls: Arc::clone(&calls),
        }));
        assert_eq!(registry.list().len(), 1);
        // A planned entry becomes real when registered.
        let mut builtins = ConnectorRegistry::with_builtins(Arc::new(MemoryVault::new())).unwrap();
        builtins.register(Arc::new(MockConnector {
            calls: Arc::clone(&calls),
        }));
        assert_eq!(builtins.list().len(), 5);
        assert!(builtins.get("mock-cloud").is_some());
    }
}
