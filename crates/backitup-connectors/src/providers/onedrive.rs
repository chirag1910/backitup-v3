//! OneDrive through Microsoft Graph. Copies go to the app's own folder
//! (Apps/BackItUp), the only part of the drive the sign-in gives access to.

use crate::providers::oauth::{open_browser, pkce_challenge, random_token, wait_for_code};
use crate::providers::util::{expired_versions, validate_remote_name};
use crate::types::{
    AuthEvent, CancelFlag, Connector, ConnectorDescriptor, ConnectorIcon, ConnectorStatus,
    TransferProgress, UploadReceipt, UploadRequest,
};
use crate::vault::SecretVault;
use crate::{ConnectorError, ONEDRIVE_ENABLED, ONEDRIVE_ID};
use reqwest::blocking::{Body, Client, Response};
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const AUTHORIZE_URL: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";
const TOKEN_URL: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/token";
const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";
const SCOPE: &str = "Files.ReadWrite.AppFolder User.Read offline_access";
/// Graph wants every part but the last to be a multiple of 320 KiB.
const CHUNK: u64 = 32 * 320 * 1024;
const ATTEMPTS: u32 = 4;
/// Windows Credential Manager holds 1280 characters an entry, and Microsoft's
/// sign-in tokens can be longer, so they are kept in pieces.
const VAULT_PIECE: usize = 1200;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);

/// The Microsoft app this build was made with. A desktop app has no secret,
/// only an id.
fn bundled_client() -> Option<&'static str> {
    if cfg!(test) {
        return None;
    }
    option_env!("BACKITUP_ONEDRIVE_CLIENT_ID").filter(|id| !id.is_empty())
}

/// Every way in starts here. Tests run the code whether or not it is on.
fn enabled() -> Result<(), ConnectorError> {
    if ONEDRIVE_ENABLED || cfg!(test) {
        Ok(())
    } else {
        Err(ConnectorError::Config(
            "OneDrive is not available yet".into(),
        ))
    }
}

pub fn onedrive_has_bundled_client() -> bool {
    bundled_client().is_some()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    client_id: String,
    /// The last three are only ever set by tests.
    #[serde(skip_serializing_if = "Option::is_none")]
    authorize_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    graph_base: Option<String>,
}

impl Settings {
    fn authorize_url(&self) -> &str {
        self.authorize_url.as_deref().unwrap_or(AUTHORIZE_URL)
    }
    fn token_url(&self) -> &str {
        self.token_url.as_deref().unwrap_or(TOKEN_URL)
    }
    fn graph(&self) -> &str {
        self.graph_base
            .as_deref()
            .unwrap_or(GRAPH_BASE)
            .trim_end_matches('/')
    }
}

/// Kept only in the OS credential vault.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Secret {
    client_id: String,
    refresh_token: String,
    account: Option<String>,
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Me {
    mail: Option<String>,
    user_principal_name: Option<String>,
    display_name: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Item {
    id: Option<String>,
    name: Option<String>,
    web_url: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Items {
    value: Vec<Item>,
    #[serde(rename = "@odata.nextLink")]
    next: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Session {
    upload_url: Option<String>,
    next_expected_ranges: Vec<String>,
}

fn parse(settings: &serde_json::Value) -> Result<Settings, ConnectorError> {
    serde_json::from_value(settings.clone())
        .map_err(|err| ConnectorError::Config(format!("invalid OneDrive settings: {err}")))
}

/// Microsoft's own explanation when it sends one, otherwise the status name.
fn error_message(status: reqwest::StatusCode, body: &str) -> String {
    let json = serde_json::from_str::<serde_json::Value>(body).unwrap_or_default();
    let said = json["error"]["message"]
        .as_str()
        .or_else(|| json["error_description"].as_str())
        // Only the first line; the rest is tracing numbers.
        .and_then(|text| text.lines().next())
        .map(|text| text.chars().take(300).collect::<String>())
        .filter(|text| !text.is_empty());
    said.unwrap_or_else(|| status.canonical_reason().unwrap_or("Unknown error").into())
}

fn ensure_success(response: Response) -> Result<Response, ConnectorError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().unwrap_or_default();
    Err(ConnectorError::Remote {
        status: status.as_u16(),
        message: error_message(status, &body),
    })
}

/// A file name as one part of a Graph address.
fn escape(name: &str) -> String {
    name.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

/// Where Graph wants the next part to start, from "26214400-" and the like.
fn next_offset(ranges: &[String]) -> Option<u64> {
    ranges.first()?.split('-').next()?.parse().ok()
}

/// Reports how far one part has got, and stops when asked to.
struct Part {
    data: Cursor<Vec<u8>>,
    start: u64,
    total: u64,
    name: String,
    cancel: CancelFlag,
    progress: Arc<dyn Fn(TransferProgress) + Send + Sync>,
    last: Instant,
}

impl Read for Part {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.is_cancelled() {
            // Not `Interrupted`: copy loops retry that one forever.
            return Err(std::io::Error::other("upload cancelled"));
        }
        let read = self.data.read(buffer)?;
        if read > 0 && self.last.elapsed() >= PROGRESS_INTERVAL {
            (self.progress)(TransferProgress {
                phase: "Uploading",
                bytes_done: self.start + self.data.position(),
                bytes_total: self.total,
                current_file: Some(self.name.clone()),
                message: None,
            });
            self.last = Instant::now();
        }
        Ok(read)
    }
}

pub struct OneDriveConnector {
    vault: Arc<dyn SecretVault>,
    http: Client,
    /// The short-lived token, kept in memory only, with when it runs out.
    access: Mutex<Option<(String, String, Instant)>>,
}

impl OneDriveConnector {
    pub fn new(vault: Arc<dyn SecretVault>) -> Result<Self, ConnectorError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(900))
            .user_agent(format!("BackItUp/{}", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            vault,
            http,
            access: Mutex::new(None),
        })
    }

    fn key(piece: usize) -> String {
        match piece {
            0 => format!("connector:{ONEDRIVE_ID}"),
            _ => format!("connector:{ONEDRIVE_ID}:{piece}"),
        }
    }

    fn load_secret(&self) -> Result<Option<Secret>, ConnectorError> {
        let Some(first) = self.vault.get(&Self::key(0))? else {
            return Ok(None);
        };
        let mut raw = first;
        for piece in 1.. {
            match self.vault.get(&Self::key(piece))? {
                Some(more) => raw.push_str(&more),
                None => break,
            }
        }
        serde_json::from_str(&raw).map(Some).map_err(|err| {
            ConnectorError::Vault(format!("stored OneDrive sign-in is invalid: {err}"))
        })
    }

    fn delete_secret(&self, from: usize) -> Result<(), ConnectorError> {
        for piece in from.. {
            if self.vault.get(&Self::key(piece))?.is_none() {
                break;
            }
            self.vault.delete(&Self::key(piece))?;
        }
        Ok(())
    }

    fn save_secret(&self, secret: &Secret) -> Result<(), ConnectorError> {
        let raw: Vec<char> = serde_json::to_string(secret)?.chars().collect();
        let pieces: Vec<String> = raw
            .chunks(VAULT_PIECE)
            .map(|piece| piece.iter().collect())
            .collect();
        // A shorter value must not be read back with an old tail on it.
        self.delete_secret(pieces.len())?;
        for (index, piece) in pieces.iter().enumerate() {
            self.vault.set(&Self::key(index), piece)?;
        }
        Ok(())
    }

    fn token_request(
        &self,
        settings: &Settings,
        form: &[(&str, &str)],
    ) -> Result<Token, ConnectorError> {
        let response = self
            .http
            .post(settings.token_url())
            .timeout(Duration::from_secs(30))
            .form(form)
            .send()?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().unwrap_or_default();
            return Err(ConnectorError::Auth(format!(
                "Microsoft sign-in failed: {}",
                error_message(status, &body)
            )));
        }
        Ok(response.json()?)
    }

    fn remember(&self, client_id: &str, token: &Token) {
        let life = Duration::from_secs(token.expires_in.unwrap_or(3600).saturating_sub(60));
        let entry = (
            client_id.to_string(),
            token.access_token.clone(),
            Instant::now() + life,
        );
        *self.access.lock().unwrap_or_else(|e| e.into_inner()) = Some(entry);
    }

    fn access_token(&self, settings: &Settings) -> Result<String, ConnectorError> {
        let mut secret = self
            .load_secret()?
            .ok_or_else(|| ConnectorError::Auth("OneDrive is not connected".into()))?;
        if secret.client_id != settings.client_id.trim() {
            return Err(ConnectorError::Auth("Connect OneDrive again".into()));
        }
        if let Some((client, token, until)) =
            &*self.access.lock().unwrap_or_else(|e| e.into_inner())
        {
            if *client == secret.client_id && *until > Instant::now() {
                return Ok(token.clone());
            }
        }
        let token = self.token_request(
            settings,
            &[
                ("client_id", secret.client_id.as_str()),
                ("refresh_token", secret.refresh_token.as_str()),
                ("grant_type", "refresh_token"),
                ("scope", SCOPE),
            ],
        )?;
        self.remember(&secret.client_id, &token);
        // Microsoft hands out a new one each time and retires the old.
        if let Some(next) = token.refresh_token.filter(|next| !next.is_empty()) {
            secret.refresh_token = next;
            self.save_secret(&secret)?;
        }
        Ok(token.access_token)
    }

    fn me(&self, settings: &Settings, token: &str) -> Result<Option<String>, ConnectorError> {
        let url = format!(
            "{}/me?$select=mail,userPrincipalName,displayName",
            settings.graph()
        );
        let response = ensure_success(self.http.get(url).bearer_auth(token).send()?)?;
        let me: Me = response.json()?;
        Ok(me.mail.or(me.user_principal_name).or(me.display_name))
    }

    fn connect_with(
        &self,
        settings: &serde_json::Value,
        progress: &mut dyn FnMut(AuthEvent),
        open: &mut dyn FnMut(&str) -> Result<(), ConnectorError>,
    ) -> Result<serde_json::Value, ConnectorError> {
        enabled()?;
        let mut parsed = parse(settings)?;
        if parsed.client_id.trim().is_empty() {
            parsed.client_id = bundled_client()
                .ok_or_else(|| {
                    ConnectorError::Config("A Microsoft application (client) ID is required".into())
                })?
                .to_string();
        }
        let client_id = parsed.client_id.trim().to_string();

        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        // Registered with Microsoft as "http://localhost"; any port is allowed.
        let redirect = format!("http://localhost:{}", listener.local_addr()?.port());
        let verifier = random_token(48);
        let state = random_token(24);
        let mut url = url::Url::parse(parsed.authorize_url())?;
        url.query_pairs_mut()
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("response_type", "code")
            .append_pair("scope", SCOPE)
            .append_pair("prompt", "select_account")
            .append_pair("state", &state)
            .append_pair("code_challenge", &pkce_challenge(&verifier))
            .append_pair("code_challenge_method", "S256");

        progress(AuthEvent::OpeningBrowser);
        open(url.as_str())?;
        progress(AuthEvent::WaitingForCallback);
        let code = wait_for_code(&listener, &state, "Microsoft")?;
        progress(AuthEvent::ExchangingCode);
        let token = self.token_request(
            &parsed,
            &[
                ("client_id", client_id.as_str()),
                ("code", code.as_str()),
                ("redirect_uri", redirect.as_str()),
                ("code_verifier", verifier.as_str()),
                ("grant_type", "authorization_code"),
                ("scope", SCOPE),
            ],
        )?;
        let refresh_token = token
            .refresh_token
            .clone()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ConnectorError::Auth("Microsoft did not allow staying signed in".into())
            })?;
        self.remember(&client_id, &token);
        let account = self.me(&parsed, &token.access_token).unwrap_or_default();
        self.save_secret(&Secret {
            client_id,
            refresh_token,
            account,
        })?;
        progress(AuthEvent::Completed);
        Ok(serde_json::to_value(&parsed)?)
    }

    /// Send the file in parts, asking where to carry on after a part fails.
    fn send_parts(
        &self,
        address: &str,
        request: &UploadRequest,
        total: u64,
        cancel: &CancelFlag,
        progress: &Arc<dyn Fn(TransferProgress) + Send + Sync>,
    ) -> Result<Item, ConnectorError> {
        let mut file = File::open(&request.source)?;
        let mut offset = 0;
        let mut failures = 0;
        loop {
            cancel.checkpoint()?;
            let length = CHUNK.min(total - offset);
            let mut data = vec![0; length as usize];
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut data)?;
            let part = Part {
                data: Cursor::new(data),
                start: offset,
                total,
                name: request.remote_name.clone(),
                cancel: cancel.clone(),
                progress: Arc::clone(progress),
                last: Instant::now(),
            };
            // The upload address is its own permission; a token must not go to it.
            let sent = self
                .http
                .put(address)
                .header(CONTENT_LENGTH, length.to_string())
                .header(
                    CONTENT_RANGE,
                    format!("bytes {offset}-{}/{total}", offset + length - 1),
                )
                .body(Body::sized(part, length))
                .send();
            cancel.checkpoint()?;
            let trouble = match sent {
                Ok(response) if response.status() == 202 => {
                    let session: Session = response.json()?;
                    offset = next_offset(&session.next_expected_ranges)
                        .filter(|next| *next < total)
                        .unwrap_or(offset + length);
                    failures = 0;
                    continue;
                }
                Ok(response) if response.status().is_success() => return Ok(response.json()?),
                Ok(response) => {
                    let status = response.status();
                    let server = status.is_server_error() || status == 429 || status == 416;
                    let error = ensure_success(response).err();
                    if !server {
                        return Err(error.unwrap_or(ConnectorError::Cancelled));
                    }
                    error.unwrap_or(ConnectorError::Cancelled)
                }
                Err(err) => ConnectorError::Http(err.without_url()),
            };
            failures += 1;
            if failures >= ATTEMPTS {
                return Err(trouble);
            }
            std::thread::sleep(Duration::from_millis(500 * u64::from(failures)));
            if let Ok(response) = self.http.get(address).send() {
                if let Ok(session) = response.json::<Session>() {
                    if let Some(next) = next_offset(&session.next_expected_ranges) {
                        offset = next.min(total.saturating_sub(1));
                    }
                }
            }
        }
    }
}

impl Connector for OneDriveConnector {
    fn descriptor(&self) -> ConnectorDescriptor {
        ConnectorDescriptor {
            id: ONEDRIVE_ID,
            name: "OneDrive",
            tagline: "Resumable upload into the BackItUp app folder.",
            description: "Sign in with your Microsoft account. BackItUp can reach only its own folder, and the sign-in is kept in Windows Credential Manager.",
            icon: ConnectorIcon::OneDrive,
            available: true,
            interactive_auth: true,
        }
    }

    fn account_label(&self) -> Option<String> {
        self.load_secret().ok().flatten()?.account
    }

    fn status(&self, settings: &serde_json::Value, _enabled: bool) -> ConnectorStatus {
        let client_id = parse(settings).unwrap_or_default().client_id;
        let (configured, connected, detail) = if client_id.trim().is_empty() {
            (false, false, "Not connected".to_string())
        } else {
            match self.load_secret() {
                Ok(Some(secret)) if secret.client_id == client_id.trim() => (
                    true,
                    true,
                    secret
                        .account
                        .unwrap_or_else(|| "OneDrive is connected".into()),
                ),
                Ok(_) => (true, false, "Connect your Microsoft account.".into()),
                Err(err) => (true, false, format!("Credential vault unavailable: {err}")),
            }
        };
        ConnectorStatus {
            configured,
            connected,
            detail,
        }
    }

    fn connect(
        &self,
        settings: &serde_json::Value,
        progress: &mut dyn FnMut(AuthEvent),
    ) -> Result<serde_json::Value, ConnectorError> {
        self.connect_with(settings, progress, &mut |url| open_browser(url))
    }

    fn test(&self, settings: &serde_json::Value) -> Result<String, ConnectorError> {
        enabled()?;
        let parsed = parse(settings)?;
        let token = self.access_token(&parsed)?;
        Ok(match self.me(&parsed, &token)? {
            Some(account) => format!("Connected to OneDrive as {account}"),
            None => "Connected to OneDrive".into(),
        })
    }

    fn upload(
        &self,
        request: &UploadRequest,
        cancel: &CancelFlag,
        progress: Arc<dyn Fn(TransferProgress) + Send + Sync>,
    ) -> Result<UploadReceipt, ConnectorError> {
        enabled()?;
        let settings = parse(&request.settings)?;
        validate_remote_name(&request.remote_name)?;
        let meta = std::fs::metadata(&request.source)?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(ConnectorError::Config(format!(
                "latest backup is not a file with anything in it: {}",
                request.source.display()
            )));
        }
        let total = meta.len();
        let emit = |phase: &'static str, done: u64| {
            progress(TransferProgress {
                phase,
                bytes_done: done,
                bytes_total: total,
                current_file: Some(request.remote_name.clone()),
                message: None,
            });
        };
        cancel.checkpoint()?;
        emit("Preparing", 0);
        let token = self.access_token(&settings)?;
        let url = format!(
            "{}/me/drive/special/approot:/{}:/createUploadSession",
            settings.graph(),
            escape(&request.remote_name)
        );
        let body = serde_json::json!({"item": {"@microsoft.graph.conflictBehavior": "replace"}});
        let response = ensure_success(self.http.post(url).bearer_auth(&token).json(&body).send()?)?;
        let session: Session = response.json()?;
        let address = session.upload_url.ok_or_else(|| ConnectorError::Remote {
            status: 200,
            message: "OneDrive did not say where to upload".into(),
        })?;
        emit("Uploading", 0);
        let item = match self.send_parts(&address, request, total, cancel, &progress) {
            Ok(item) => item,
            Err(err) => {
                // Frees the space the unfinished parts hold.
                let _ = self
                    .http
                    .delete(&address)
                    .timeout(Duration::from_secs(15))
                    .send();
                return Err(if cancel.is_cancelled() {
                    ConnectorError::Cancelled
                } else {
                    err
                });
            }
        };
        emit("Finishing", total);
        Ok(UploadReceipt {
            remote_id: item.id,
            remote_url: item.web_url,
            bytes_sent: total,
            sha256: None,
            provider_message: Some(format!(
                "Uploaded {} to OneDrive",
                item.name.unwrap_or_else(|| request.remote_name.clone())
            )),
        })
    }

    fn prune(
        &self,
        settings: &serde_json::Value,
        base: &str,
        current: &str,
        keep: u32,
    ) -> Result<(), ConnectorError> {
        enabled()?;
        let settings = parse(settings)?;
        let token = self.access_token(&settings)?;
        let mut next = Some(format!(
            "{}/me/drive/special/approot/children?$select=id,name&$top=200",
            settings.graph()
        ));
        let mut files = Vec::new();
        while let Some(url) = next {
            let response = ensure_success(self.http.get(url).bearer_auth(&token).send()?)?;
            let page: Items = response.json()?;
            files.extend(
                page.value
                    .into_iter()
                    .filter_map(|item| Some((item.name?, item.id?))),
            );
            next = page.next;
        }
        for id in expired_versions(files, base, current, keep) {
            let url = format!("{}/me/drive/items/{}", settings.graph(), escape(&id));
            ensure_success(self.http.delete(url).bearer_auth(&token).send()?)?;
        }
        Ok(())
    }

    /// Microsoft has no call to revoke a sign-in; forgetting it is all there is.
    fn disconnect(&self, _settings: &serde_json::Value) -> Result<(), ConnectorError> {
        *self.access.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.delete_secret(0)
    }
}

#[cfg(test)]
#[path = "onedrive_tests.rs"]
mod tests;
