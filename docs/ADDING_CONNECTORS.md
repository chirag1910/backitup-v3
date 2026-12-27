# Adding a backup destination

BackItUp talks to every destination through one trait, `Connector`, in `crates/backitup-connectors/src/types.rs`. The service, CLI and desktop UI contain no provider-specific upload branches: they look up an implementation in `ConnectorRegistry`, persist its non-secret settings in SQLite, and ask it to connect, test, upload or disconnect.

Local folders/NAS and Google Drive are implemented. OneDrive and Dropbox are planned descriptors with no implementation behind them; connecting to a planned ID is rejected.

## The contract

| Method | Purpose and expectations |
| --- | --- |
| `descriptor()` | Stable ID/name/tagline, icon, availability and whether authorization is interactive. Mark a real provider `available: true`. |
| `status(settings, enabled)` | Cheap configuration/readiness description for the UI and CLI. It should not upload or mutate data. Google's implementation only inspects saved settings and the vault, not the network. |
| `connect(settings, progress)` | Validate input, perform any authorization, persist secrets through the injected `SecretVault`, and return **only non-secret settings** for SQLite. `settings` may contain one-time secret material supplied by the CLI. |
| `account_label()` | Optional. The signed-in account, saved with each upload. |
| `test(settings)` | Verify access with a read/write probe or harmless API call without changing saved configuration. Return a human-readable success message. |
| `upload(request, cancel, progress)` | Send `request.source` under `request.remote_name`, checking `cancel` in loops and reporting progress. Return bytes sent and any remote ID/URL/checksum. |
| `disconnect(settings)` | Remove tokens/cached credentials from the vault. Non-secret configuration is deliberately retained by the service. |

All trait methods take `&self`; a connector must be `Send + Sync` because uploads run on worker threads. Do not add global mutable state for a job—put job data in the request or a per-call struct.

Relevant types, all re-exported from `backitup_connectors`:

- `ConnectorDescriptor`, `ConnectorIcon`, `ConnectorStatus`
- `UploadRequest` (`source`, `remote_name`, `settings`)
- `UploadReceipt` (`remote_id`, `remote_url`, `bytes_sent`, `sha256`, `provider_message`)
- `CancelFlag` and `TransferProgress`
- `SecretVault` with `MemoryVault` for tests and the Windows Credential Manager-backed `KeyringVault` in production
- `ConnectorError` (`Config`, `Auth`, `Remote`, `Cancelled`, `Io`, `Http`, `Json`, `Url`, `Vault`)

## Add a provider in ten steps

### 1. Define a stable ID

Add a constant in `crates/backitup-connectors/src/lib.rs`:

```rust
pub const EXAMPLE_ID: &str = "example-cloud";
```

Use lowercase kebab-case. It becomes the SQLite connector key and the value used by `connectors connect`, `--upload-connector`, etc. Keep it stable after release; changing it orphans saved settings and vault entries.

### 2. Create the provider module

Add `crates/backitup-connectors/src/providers/example_cloud.rs`, then wire it in `providers/mod.rs`:

```rust
mod example_cloud;
pub use example_cloud::ExampleConnector;
```

### 3. Separate settings from secrets

Model non-secret settings separately from credentials. Non-secret settings are serialized to SQLite; secrets go only to `SecretVault`. Add `#[serde(default)]` to settings structs so adding optional fields does not invalidate existing rows. Response DTOs must match the provider's JSON field names (for example, Google's `DriveUser` uses `#[serde(rename_all = "camelCase")]` to read `emailAddress`).

```rust
use crate::{
    AuthEvent, CancelFlag, Connector, ConnectorDescriptor, ConnectorError, ConnectorIcon,
    ConnectorStatus, SecretVault, TransferProgress, UploadReceipt, UploadRequest,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct ExampleSettings {
    folder_id: String,
    /// Optional endpoint override used by tests or self-hosted mocks.
    #[serde(skip_serializing_if = "Option::is_none")]
    api_base: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ExampleSecret {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_at_ms: Option<i64>,
}

pub struct ExampleConnector {
    http: reqwest::blocking::Client,
    vault: Arc<dyn SecretVault>,
}

impl ExampleConnector {
    pub fn new(vault: Arc<dyn SecretVault>) -> Result<Self, ConnectorError> {
        let http = reqwest::blocking::Client::builder()
            .user_agent("BackItUp/0.1")
            .build()?;
        Ok(Self { http, vault })
    }

    fn vault_key() -> &'static str {
        "connector:example-cloud"
    }
}
```

The exact secret schema is provider-specific. The important invariant is that the JSON passed to `store.save_connector` never contains tokens or client secrets. Google's `connect_interactive` is a useful reference: it reads a transient `client_secret`, exchanges the code, stores `GoogleSecret` in the vault, and returns serialized `GoogleSettings`, which has no secret fields.

### 4. Implement the descriptor and status

```rust
impl Connector for ExampleConnector {
    fn descriptor(&self) -> ConnectorDescriptor {
        ConnectorDescriptor {
            id: "example-cloud",
            name: "Example Cloud",
            tagline: "Off-site copy in an Example Cloud folder.",
            description: "Uses an app-managed folder and streams each finished archive.",
            icon: ConnectorIcon::OneDrive, // reuse unless a new icon is added
            available: true,
            interactive_auth: true,
        }
    }

    fn status(&self, settings: &serde_json::Value, _enabled: bool) -> ConnectorStatus {
        let parsed: ExampleSettings =
            serde_json::from_value(settings.clone()).unwrap_or_default();
        let configured = !parsed.folder_id.trim().is_empty();
        let secret = self
            .vault
            .get(Self::vault_key())
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<ExampleSecret>(&raw).ok());
        let connected = configured
            && secret
                .as_ref()
                .and_then(|s| s.refresh_token.as_deref().or(s.access_token.as_deref()))
                .is_some();
        ConnectorStatus {
            configured,
            connected,
            detail: if connected {
                format!("App folder: {}", parsed.folder_id)
            } else if configured {
                "Sign in to finish connecting.".into()
            } else {
                "Choose an app folder and sign in.".into()
            },
        }
    }
    // connect, test, upload and disconnect are covered below
}
```

`configured` means non-secret setup exists; `connected` should mean the connector is ready to attempt an upload. The service checks both before manual and automatic uploads. Connector enable/disable is a service-side state and is passed as the `enabled` argument for status rendering if a provider wants to reflect it.

### 5. Implement `connect` and keep secrets out of the return value

`connect` may receive a mix of saved settings and new one-time inputs. For example, a CLI credentials-file flow can put `client_secret` into the incoming JSON. Parse what you need, perform OAuth or token validation, write the secret to the vault, and serialize only the non-secret settings back:

```rust
fn connect(
    &self,
    settings: &serde_json::Value,
    progress: &mut dyn FnMut(AuthEvent),
) -> Result<serde_json::Value, ConnectorError> {
    let parsed: ExampleSettings =
        serde_json::from_value(settings.clone())
            .map_err(|err| ConnectorError::Config(format!("invalid settings: {err}")))?;
    if parsed.folder_id.trim().is_empty() {
        return Err(ConnectorError::Config("folder_id is required".into()));
    }

    // Replace this with the provider's authorization flow.
    progress(AuthEvent::OpeningBrowser);
    progress(AuthEvent::WaitingForCallback);
    let token = self.authorize(&parsed)?; // returns ExampleSecret, never serialized to SQLite
    progress(AuthEvent::ExchangingCode);
    let raw = serde_json::to_string(&token)?;
    self.vault.set(Self::vault_key(), &raw)?;
    progress(AuthEvent::Completed);

    Ok(serde_json::to_value(&parsed)?)
}
```

The service saves the returned settings, preserving the existing enabled/disabled state (a brand-new connector defaults to enabled), and reports readiness. It never calls a provider-specific function.

For browser OAuth, follow the Google implementation's security properties: bind a random loopback port, create a random PKCE verifier/challenge and `state`, set a finite timeout, validate the returned state before exchanging the code, and never log codes/tokens or return them in errors. The Google provider splits this into a private helper that accepts a browser-opener closure, which makes browser failure/state-mismatch/callback tests possible without opening a real browser.

### 6. Implement `test`

`test` should use the stored settings/vault and fail with a useful message on invalid access. It should not enable, connect or modify configuration. Example patterns:

- write and delete a random probe file in the destination folder (local connector);
- call an identity/profile endpoint (Google);
- create and delete a temporary upload session or list the app folder without writing.

Map user-fixable missing fields to `ConnectorError::Config`, rejected credentials to `Auth`, and remote failures to `Remote { status, message }`. Sanitize response bodies before putting them in errors.

### 7. Implement `upload`

Minimum requirements:

1. Parse and validate settings; validate `request.remote_name` with the core archive-name rules. Google/local do this with a small provider utility around `backitup_core::validate_archive_name`.
2. Check that `request.source` is a regular file and read its size.
3. Call `cancel.checkpoint()?` before starting and between chunks/timeouts.
4. Emit `TransferProgress` phases such as `Preparing`, `Uploading`/`Copying`, `Verifying` and `Finishing`, with monotonic byte counts and the final total.
5. On success, return an `UploadReceipt` with accurate `bytes_sent` and whichever remote identifiers the API supplies.
6. On cancellation return `ConnectorError::Cancelled`; map HTTP failures through the connector error type.

The progress callback is an `Arc<dyn Fn(TransferProgress) + Send + Sync>` because it is invoked from blocking upload code. Keep `cancel` checks cheap. Do not buffer an entire archive in memory: stream it with a bounded buffer (the built-ins use 1 MiB), and use a bounded progress interval (80 ms in the built-ins) so the UI is not flooded.

For a local destination, write to a unique temp file in the destination folder, flush/sync it, optionally verify its SHA-256, and only then atomically replace the final name. `providers/util.rs::atomic_replace` uses an extended-length `MoveFileExW` on Windows, so long destinations work and a failed upload leaves the previous copy intact.

For cloud providers, prefer a resumable/chunked protocol. The trait's `UploadRequest` intentionally does not yet expose a durable upload session or offset; today's Google provider uses the provider's resumable session mode but sends one streaming PUT and returns failure if it is interrupted. Real cross-process resume should be designed as an extension to the SDK rather than hidden in UI code.

### 8. Implement `disconnect`

Delete the vault entry and, when the provider supports it, revoke the token first. A missing vault entry must be a success, not an error. Leave non-secret settings alone; the service's user-facing operation is "disconnect", not "delete all configuration". For Google, revocation is best-effort with a short timeout and deletion happens regardless.

### 9. Register the implementation

In `crates/backitup-connectors/src/lib.rs`, re-export the provider:

```rust
pub use providers::{ExampleConnector, GoogleDriveConnector, LocalFolderConnector};
```

In `ConnectorRegistry::with_builtins(vault)` in `registry.rs`, clone the vault handle as needed and register the provider:

```rust
registry.register(Arc::new(ExampleConnector::new(Arc::clone(&vault))?));
```

`register` replaces an entry with the same ID or appends a new one. If you are implementing a planned provider, register it under the existing `onedrive`/`dropbox` ID and remove the placeholder descriptor push. Also update the registry test that currently asserts four descriptors and two available providers. There is no other central list to edit.

Generic CLI/UI operations work automatically after registration:

```powershell
backitup connectors list
backitup connectors show example-cloud
backitup connectors connect example-cloud --settings-json '{"folder_id":"abc123"}'
backitup connectors test example-cloud
backitup connectors enable example-cloud
backitup connectors disconnect example-cloud
backitup settings set --upload-connector example-cloud --auto-upload true
```

Add dedicated `connectors connect` flags only when they materially improve usability. Today `ConnectArgs` has Google- and local-specific flags plus a generic `--settings-json`; the generic path is enough to exercise any new connector. Any dedicated secret option must follow Google's pattern: accept transient input, store it via the vault, and never include it in the returned settings object.

### 10. Decide the icon and UI details

The connector list, enable/disable toggle, connect/test/disconnect buttons and upload-defaults panel are generated from the registry and descriptor. If an existing `ConnectorIcon` is acceptable, no UI edit is required.

A new icon variant requires:

- adding it to `ConnectorIcon` in `backitup-connectors/src/types.rs`;
- adding its geometric drawing in `crates/backitup-app/src/icons.rs::paint_connector_icon`;
- adding its accent/label colors in `crates/backitup-app/src/app.rs::connector_colors` (the match is exhaustive);
- updating any exhaustive matches and icon tests.

The app's connector-specific Google OAuth settings form currently knows Google's fields (`client_id`, `folder_id`, credentials file). New provider-specific setup fields need a small UI addition if they must be entered beyond generic JSON; the service/CLI path remains provider-neutral. Do not copy network or vault logic into the UI.

## Testing a provider

Every connector should have deterministic tests that use `MemoryVault` and never contact a real provider. The Google mock suite in `providers/google_drive_mock_tests.rs` is the reference.

Recommended test matrix:

- descriptor and status for unconfigured, configured-but-not-connected, connected, disabled and vault-error states;
- invalid settings and invalid remote names;
- `connect` removes all transient secrets from its return value and persists only the intended secret under its vault key;
- OAuth callback success, state mismatch, provider error, timeout/browser-open failure and token exchange failure (use an injected opener/callback helper where necessary);
- token reuse, expiry refresh, refresh rotation and server rejection;
- folder creation versus configured/reused folder;
- upload create versus update, zero-byte files, correct `bytes_sent`, progress monotonicity and receipt fields;
- remote HTTP errors, malformed JSON, missing location/ID and response-body sanitization;
- cancellation before and during a transfer;
- `disconnect` revokes, deletes the vault entry, tolerates an already-missing entry and keeps settings;
- if the provider uses a local destination, atomic replacement and optional checksum verification.

An in-process mock HTTP server avoids browser automation and network flakes:

1. Bind a `TcpListener` to `127.0.0.1:0` in a test thread.
2. Record requests and serve canned JSON with expected status/headers; support both new-file and update upload-session endpoints.
3. Expose endpoint-override fields in the connector's settings exactly as Google does (`authorize_url`, `token_url`, `api_base`, `upload_base`, `revoke_url`), then pass them in a test settings JSON. Never default these to the mock; production defaults remain the real HTTPS endpoints.
4. Run the test against the mock via the connector API and assert recorded method, path, headers/body and the resulting vault/SQLite-safe settings.

Do not add a test that requires a live account to the normal `cargo test` path. Live provider validation belongs in a separately gated/manual suite with credentials supplied from the environment. The CLI's generic `--settings-json` and `connectors test` are useful for that manual pass.

## Checklist

- [ ] Stable lowercase ID and new public constant (or reuse the planned ID).
- [ ] Provider module implements every `Connector` method.
- [ ] Settings are non-secret and have serde defaults; secrets only go through `SecretVault`.
- [ ] No token/client secret is returned by `connect`, persisted by SQLite, printed, or embedded in errors.
- [ ] `status` is cheap; `test` validates real access without side effects.
- [ ] Upload streams with bounded memory, checks cancellation and reports monotonic progress.
- [ ] Local replacements are atomic; cloud uploads handle existing files predictably.
- [ ] Disconnect revokes when possible and tolerates no cached secret.
- [ ] Registered in `with_builtins`; planned placeholder removed; registry tests updated.
- [ ] Mock tests cover the success paths, cancellation and provider errors; `cargo test --workspace --locked` is green.
- [ ] README/connector docs mention the provider and any user setup steps.

That is the whole extension point: a `Connector` implementation, a registration line, optionally an icon and a focused UI form, and tests. The service, storage, scheduler, CLI orchestration and common upload pipeline do not need to change.
