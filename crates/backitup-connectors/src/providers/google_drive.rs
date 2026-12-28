use crate::providers::util::{expired_versions, validate_remote_name};
use crate::types::{
    AuthEvent, CancelFlag, Connector, ConnectorDescriptor, ConnectorIcon, ConnectorStatus,
    TransferProgress, UploadReceipt, UploadRequest,
};
use crate::vault::SecretVault;
use crate::{ConnectorError, GOOGLE_DRIVE_ID};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use reqwest::blocking::{Body, Client, Response};
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, LOCATION};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DEFAULT_AUTHORIZE_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const DEFAULT_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const DEFAULT_API_BASE: &str = "https://www.googleapis.com/drive/v3";
const DEFAULT_UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3";
const DEFAULT_REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
const DRIVE_SCOPE: &str = "https://www.googleapis.com/auth/drive.file openid email";
const FOLDER_NAME: &str = "BackItUp";
const PROGRESS_INTERVAL: Duration = Duration::from_millis(80);
const AUTH_TIMEOUT: Duration = Duration::from_secs(180);

/// Non-secret Google Drive configuration. OAuth test overrides are optional
/// fields used only by the integration tests and self-hosted mock servers.
/// The Google app this build was made with, so signing in is one click. The
/// values come from the build environment and are never in the repository.
fn bundled_client() -> Option<(&'static str, &'static str)> {
    // Tests must behave the same with or without a key on this PC, and must
    // never start a real sign-in.
    if cfg!(test) {
        return None;
    }
    match (
        option_env!("BACKITUP_GOOGLE_CLIENT_ID"),
        option_env!("BACKITUP_GOOGLE_CLIENT_SECRET"),
    ) {
        (Some(id), Some(secret)) if !id.is_empty() && !secret.is_empty() => Some((id, secret)),
        _ => None,
    }
}

pub fn google_has_bundled_client() -> bool {
    bundled_client().is_some()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct GoogleSettings {
    client_id: String,
    folder_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    authorize_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    api_base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    upload_base: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoke_url: Option<String>,
}

impl GoogleSettings {
    fn authorize_url(&self) -> &str {
        self.authorize_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(DEFAULT_AUTHORIZE_URL)
    }
    fn token_url(&self) -> &str {
        self.token_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(DEFAULT_TOKEN_URL)
    }
    fn api_base(&self) -> &str {
        self.api_base
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(DEFAULT_API_BASE)
            .trim_end_matches('/')
    }
    fn upload_base(&self) -> &str {
        self.upload_base
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(DEFAULT_UPLOAD_BASE)
            .trim_end_matches('/')
    }
    fn revoke_url(&self) -> &str {
        self.revoke_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(DEFAULT_REVOKE_URL)
    }
}

/// This entire structure is serialized only into the OS credential vault.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct GoogleSecret {
    client_id: String,
    client_secret: Option<String>,
    refresh_token: Option<String>,
    access_token: Option<String>,
    expires_at_ms: Option<i64>,
    account_email: Option<String>,
}

fn parse_settings(settings: &serde_json::Value) -> Result<GoogleSettings, ConnectorError> {
    serde_json::from_value(settings.clone())
        .map_err(|err| ConnectorError::Config(format!("invalid Google Drive settings: {err}")))
}

fn sanitize_body(text: &str) -> String {
    let compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() > 500 {
        let mut short: String = compact.chars().take(500).collect();
        short.push('…');
        short
    } else {
        compact
    }
}

/// Google's own explanation when it sends one, otherwise the status name, so a
/// web error page never reaches the screen.
fn error_message(status: reqwest::StatusCode, body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|json| json["error"]["message"].as_str().map(sanitize_body))
        .unwrap_or_else(|| {
            let body = body.trim();
            if body.is_empty() || body.starts_with('<') {
                status.canonical_reason().unwrap_or("Unknown error").into()
            } else {
                sanitize_body(body)
            }
        })
}

fn ensure_success(response: Response) -> Result<Response, ConnectorError> {
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else {
        let body = response.text().unwrap_or_default();
        Err(ConnectorError::Remote {
            status: status.as_u16(),
            message: error_message(status, &body),
        })
    }
}

fn escape_query_value(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

fn mime_type(remote_name: &str) -> &'static str {
    let lower = remote_name.to_ascii_lowercase();
    if lower.ends_with(".zip") {
        "application/zip"
    } else if lower.ends_with(".zst") || lower.ends_with(".zstd") {
        "application/zstd"
    } else {
        "application/octet-stream"
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn random_token(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buffer);
    URL_SAFE_NO_PAD.encode(buffer)
}

fn build_authorize_url(
    settings: &GoogleSettings,
    redirect_uri: &str,
    state: &str,
    challenge: &str,
) -> Result<url::Url, ConnectorError> {
    let mut url = url::Url::parse(settings.authorize_url())?;
    url.query_pairs_mut()
        .append_pair("client_id", settings.client_id.trim())
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", DRIVE_SCOPE)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("include_granted_scopes", "true")
        .append_pair("state", state)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256");
    Ok(url)
}

fn open_browser(url: &str) -> Result<(), ConnectorError> {
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut cmd = Command::new("rundll32.exe");
        cmd.arg("url.dll,FileProtocolHandler").arg(url);
        cmd
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut cmd = Command::new("open");
        cmd.arg(url);
        cmd
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(url);
        cmd
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| ConnectorError::Auth(format!("could not open the browser: {err}")))?;
    Ok(())
}

fn respond(stream: &mut TcpStream, status: &str, title: &str, message: &str) {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body style=\"font-family:Segoe UI,sans-serif;background:#121214;color:#f1eef6;padding:48px\">\
         <h1 style=\"color:#ff7a2f\">{title}</h1><p>{message}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct DriveFile {
    id: Option<String>,
    name: Option<String>,
    #[serde(rename = "webViewLink")]
    web_view_link: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct DriveFileList {
    files: Vec<DriveFile>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct DriveAbout {
    user: DriveUser,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct DriveUser {
    email_address: Option<String>,
    display_name: Option<String>,
}

struct ProgressReader {
    file: File,
    cancel: CancelFlag,
    progress: Arc<dyn Fn(TransferProgress) + Send + Sync>,
    remote_name: String,
    total: u64,
    done: u64,
    last_emit: Instant,
}

impl Read for ProgressReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if self.cancel.is_cancelled() {
            // Not `Interrupted`: copy loops retry that one forever.
            return Err(std::io::Error::other("upload cancelled"));
        }
        let read = self.file.read(buffer)?;
        if read > 0 {
            self.done = self.done.saturating_add(read as u64);
            if self.last_emit.elapsed() >= PROGRESS_INTERVAL || self.done >= self.total {
                (self.progress)(TransferProgress {
                    phase: "Uploading",
                    bytes_done: self.done,
                    bytes_total: self.total,
                    current_file: Some(self.remote_name.clone()),
                    message: None,
                });
                self.last_emit = Instant::now();
            }
        }
        Ok(read)
    }
}

pub struct GoogleDriveConnector {
    vault: Arc<dyn SecretVault>,
    http: Client,
}

impl GoogleDriveConnector {
    pub fn new(vault: Arc<dyn SecretVault>) -> Result<Self, ConnectorError> {
        let http = Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(900))
            .user_agent(format!("BackItUp/{}", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { vault, http })
    }

    fn vault_key() -> String {
        format!("connector:{GOOGLE_DRIVE_ID}")
    }

    fn load_secret(&self) -> Result<Option<GoogleSecret>, ConnectorError> {
        match self.vault.get(&Self::vault_key())? {
            None => Ok(None),
            Some(raw) => {
                let secret = serde_json::from_str::<GoogleSecret>(&raw).map_err(|err| {
                    ConnectorError::Vault(format!("stored Google credential is invalid: {err}"))
                })?;
                Ok(Some(secret))
            }
        }
    }

    fn save_secret(&self, secret: &GoogleSecret) -> Result<(), ConnectorError> {
        let raw = serde_json::to_string(secret)?;
        self.vault.set(&Self::vault_key(), &raw)
    }

    fn status_from(&self, settings: &GoogleSettings) -> ConnectorStatus {
        let client_id = settings.client_id.trim();
        if client_id.is_empty() {
            return ConnectorStatus {
                configured: false,
                connected: false,
                detail: "Not connected".into(),
            };
        }
        match self.load_secret() {
            Ok(Some(secret))
                if secret.client_id == client_id
                    && secret
                        .client_secret
                        .as_deref()
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false) =>
            {
                if secret
                    .refresh_token
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
                {
                    ConnectorStatus {
                        configured: true,
                        connected: true,
                        detail: secret
                            .account_email
                            .unwrap_or_else(|| "Google Drive is authorized.".into()),
                    }
                } else {
                    ConnectorStatus {
                        configured: true,
                        connected: false,
                        detail: "OAuth client saved. Connect your Google account.".into(),
                    }
                }
            }
            Ok(_) => ConnectorStatus {
                configured: false,
                connected: false,
                detail: "Add and save your Google OAuth client secret.".into(),
            },
            Err(err) => ConnectorStatus {
                configured: true,
                connected: false,
                detail: format!("Credential vault unavailable: {err}"),
            },
        }
    }

    fn fetch_about(
        &self,
        settings: &GoogleSettings,
        access_token: &str,
    ) -> Result<DriveAbout, ConnectorError> {
        let url = format!(
            "{}/about?fields=user(emailAddress,displayName)",
            settings.api_base()
        );
        let response = self.http.get(url).bearer_auth(access_token).send()?;
        let response = ensure_success(response)?;
        Ok(response.json::<DriveAbout>()?)
    }

    fn access_token(&self, settings: &GoogleSettings) -> Result<String, ConnectorError> {
        let secret = self
            .load_secret()?
            .ok_or_else(|| ConnectorError::Auth("Google Drive is not connected".into()))?;
        if secret.client_id != settings.client_id.trim() {
            return Err(ConnectorError::Auth(
                "Google OAuth client changed; reconnect Google Drive".into(),
            ));
        }
        let now = now_ms();
        if let (Some(token), Some(expires)) = (&secret.access_token, secret.expires_at_ms) {
            if !token.trim().is_empty() && expires > now + 60_000 {
                return Ok(token.clone());
            }
        }
        let refresh = secret.refresh_token.clone().ok_or_else(|| {
            ConnectorError::Auth("Google Drive needs to be connected again".into())
        })?;
        let client_secret = secret.client_secret.clone().unwrap_or_default();
        let mut form: Vec<(&str, &str)> = vec![
            ("client_id", settings.client_id.trim()),
            ("refresh_token", refresh.as_str()),
            ("grant_type", "refresh_token"),
        ];
        if !client_secret.is_empty() {
            form.push(("client_secret", client_secret.as_str()));
        }
        let response = self
            .http
            .post(settings.token_url())
            .timeout(Duration::from_secs(30))
            .form(&form)
            .send()?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.text().unwrap_or_default();
            return Err(ConnectorError::Auth(format!(
                "Google token refresh failed (HTTP {status}): {}",
                sanitize_body(&body)
            )));
        }
        let token: TokenResponse = response.json()?;
        let mut updated = secret;
        updated.access_token = Some(token.access_token.clone());
        updated.expires_at_ms = Some(now + token.expires_in.unwrap_or(3600).max(0) * 1000);
        if let Some(refresh) = token.refresh_token {
            if !refresh.trim().is_empty() {
                updated.refresh_token = Some(refresh);
            }
        }
        self.save_secret(&updated)?;
        Ok(token.access_token)
    }

    fn exchange_code(
        &self,
        settings: &GoogleSettings,
        code: &str,
        redirect_uri: &str,
        verifier: &str,
        client_secret: &str,
    ) -> Result<TokenResponse, ConnectorError> {
        let mut form: Vec<(&str, &str)> = vec![
            ("code", code),
            ("client_id", settings.client_id.trim()),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
            ("code_verifier", verifier),
        ];
        if !client_secret.is_empty() {
            form.push(("client_secret", client_secret));
        }
        let response = self
            .http
            .post(settings.token_url())
            .timeout(Duration::from_secs(30))
            .form(&form)
            .send()?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.text().unwrap_or_default();
            return Err(ConnectorError::Auth(format!(
                "Google code exchange failed (HTTP {status}): {}",
                sanitize_body(&body)
            )));
        }
        Ok(response.json::<TokenResponse>()?)
    }

    fn oauth_interactive(
        &self,
        settings: &GoogleSettings,
        client_secret: &str,
        open_browser_fn: &mut dyn FnMut(&str) -> Result<(), ConnectorError>,
        progress: &mut dyn FnMut(AuthEvent),
    ) -> Result<(TokenResponse, String, String), ConnectorError> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}");
        let verifier = random_token(48);
        let challenge = pkce_challenge(&verifier);
        let state = random_token(24);
        let authorize_url = build_authorize_url(settings, &redirect_uri, &state, &challenge)?;

        progress(AuthEvent::OpeningBrowser);
        open_browser_fn(authorize_url.as_str())?;
        progress(AuthEvent::WaitingForCallback);
        let deadline = Instant::now() + AUTH_TIMEOUT;
        let code = loop {
            if Instant::now() >= deadline {
                return Err(ConnectorError::Auth(
                    "Google sign-in timed out after 3 minutes. Try connecting again.".into(),
                ));
            }
            match listener.accept() {
                Ok((mut stream, _addr)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    let mut buffer = [0u8; 16 * 1024];
                    let count = stream.read(&mut buffer).unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..count]);
                    let target = request
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/");
                    if target.starts_with("/favicon.ico") {
                        respond(
                            &mut stream,
                            "404 Not Found",
                            "Not found",
                            "Nothing to see here.",
                        );
                        continue;
                    }
                    let parsed = match url::Url::parse(&format!("http://127.0.0.1{target}")) {
                        Ok(url) => url,
                        Err(_) => {
                            respond(
                                &mut stream,
                                "400 Bad Request",
                                "Invalid request",
                                "Try again.",
                            );
                            continue;
                        }
                    };
                    let mut returned_state = None;
                    let mut returned_code = None;
                    let mut returned_error = None;
                    for (key, value) in parsed.query_pairs() {
                        match key.as_ref() {
                            "state" => returned_state = Some(value.to_string()),
                            "code" => returned_code = Some(value.to_string()),
                            "error" => returned_error = Some(value.to_string()),
                            _ => {}
                        }
                    }
                    if let Some(error) = returned_error {
                        respond(
                            &mut stream,
                            "200 OK",
                            "Sign-in was not completed",
                            "You can close this tab and return to BackItUp.",
                        );
                        return Err(ConnectorError::Auth(format!(
                            "Google sign-in was declined ({error})"
                        )));
                    }
                    if returned_state.as_deref() != Some(state.as_str()) {
                        respond(
                            &mut stream,
                            "400 Bad Request",
                            "Sign-in check failed",
                            "The security state did not match. Close this tab and try again.",
                        );
                        return Err(ConnectorError::Auth(
                            "OAuth state mismatch; sign-in was rejected".into(),
                        ));
                    }
                    let Some(code) = returned_code else {
                        respond(
                            &mut stream,
                            "400 Bad Request",
                            "Missing authorization code",
                            "Close this tab and try connecting again.",
                        );
                        continue;
                    };
                    respond(
                        &mut stream,
                        "200 OK",
                        "BackItUp is connected",
                        "Google sign-in is complete. You can close this tab and return to BackItUp.",
                    );
                    break code;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(err) => return Err(ConnectorError::Io(err)),
            }
        };
        progress(AuthEvent::ExchangingCode);
        let token = self.exchange_code(settings, &code, &redirect_uri, &verifier, client_secret)?;
        Ok((token, redirect_uri, verifier))
    }

    fn ensure_folder(
        &self,
        settings: &GoogleSettings,
        access_token: &str,
    ) -> Result<String, ConnectorError> {
        let existing = settings.folder_id.trim();
        if !existing.is_empty() {
            return Ok(existing.to_string());
        }
        let query = format!(
            "name = '{FOLDER_NAME}' and mimeType = 'application/vnd.google-apps.folder' and trashed = false"
        );
        let response = self
            .http
            .get(format!("{}/files", settings.api_base()))
            .bearer_auth(access_token)
            .query(&[
                ("q", query.as_str()),
                ("spaces", "drive"),
                ("fields", "files(id,name)"),
                ("pageSize", "10"),
            ])
            .send()?;
        let response = ensure_success(response)?;
        let list: DriveFileList = response.json()?;
        if let Some(id) = list.files.into_iter().find_map(|file| file.id) {
            return Ok(id);
        }
        let metadata = serde_json::json!({
            "name": FOLDER_NAME,
            "mimeType": "application/vnd.google-apps.folder"
        });
        let response = self
            .http
            .post(format!("{}/files", settings.api_base()))
            .bearer_auth(access_token)
            .query(&[("fields", "id,name")])
            .json(&metadata)
            .send()?;
        let response = ensure_success(response)?;
        let created: DriveFile = response.json()?;
        created.id.ok_or_else(|| ConnectorError::Remote {
            status: 200,
            message: "Google Drive did not return the new BackItUp folder id".into(),
        })
    }

    fn find_existing(
        &self,
        settings: &GoogleSettings,
        access_token: &str,
        folder_id: &str,
        remote_name: &str,
    ) -> Result<Option<DriveFile>, ConnectorError> {
        let q = format!(
            "name = '{}' and '{}' in parents and trashed = false",
            escape_query_value(remote_name),
            escape_query_value(folder_id)
        );
        let response = self
            .http
            .get(format!("{}/files", settings.api_base()))
            .bearer_auth(access_token)
            .query(&[
                ("q", q.as_str()),
                ("spaces", "drive"),
                ("fields", "files(id,name)"),
                ("pageSize", "10"),
                ("orderBy", "modifiedTime desc"),
            ])
            .send()?;
        let response = ensure_success(response)?;
        let list: DriveFileList = response.json()?;
        Ok(list.files.into_iter().next())
    }

    #[allow(clippy::too_many_arguments)]
    fn connect_interactive(
        &self,
        settings: &serde_json::Value,
        progress: &mut dyn FnMut(AuthEvent),
        open_browser_fn: &mut dyn FnMut(&str) -> Result<(), ConnectorError>,
    ) -> Result<serde_json::Value, ConnectorError> {
        let mut parsed = parse_settings(settings)?;
        if parsed.client_id.trim().is_empty() {
            let (id, _) = bundled_client().ok_or_else(|| {
                ConnectorError::Config("Google OAuth client ID is required".into())
            })?;
            parsed.client_id = id.to_string();
        }
        let existing = self.load_secret()?;
        let transient_secret = settings
            .get("client_secret")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let mut secret = match existing {
            Some(secret) if secret.client_id == parsed.client_id.trim() => secret,
            _ => GoogleSecret {
                client_id: parsed.client_id.trim().to_string(),
                ..Default::default()
            },
        };
        if let Some(client_secret) = transient_secret {
            secret.client_secret = Some(client_secret);
        }
        let client_secret = secret
            .client_secret
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                bundled_client()
                    .filter(|(id, _)| *id == parsed.client_id.trim())
                    .map(|(_, secret)| secret.to_string())
            })
            .ok_or_else(|| {
                ConnectorError::Config(
                    "Google OAuth client secret is required. Enter it or import the desktop client JSON."
                        .into(),
                )
            })?;
        // Persist the client secret before the browser flow so a refresh token
        // returned later can be saved together with it.
        self.save_secret(&secret)?;
        let (token, _redirect_uri, _verifier) =
            self.oauth_interactive(&parsed, &client_secret, open_browser_fn, progress)?;
        let refresh_token = token
            .refresh_token
            .filter(|value| !value.trim().is_empty())
            .or_else(|| secret.refresh_token.clone())
            .ok_or_else(|| {
                ConnectorError::Auth(
                    "Google did not return a refresh token. Remove BackItUp from your Google account's third-party access, then connect again."
                        .into(),
                )
            })?;
        let now = now_ms();
        secret.client_id = parsed.client_id.trim().to_string();
        secret.client_secret = Some(client_secret);
        secret.access_token = Some(token.access_token);
        secret.expires_at_ms = Some(now + token.expires_in.unwrap_or(3600).max(0) * 1000);
        secret.refresh_token = Some(refresh_token);
        self.save_secret(&secret)?;
        if let Ok(about) = self.fetch_about(&parsed, secret.access_token.as_deref().unwrap_or("")) {
            secret.account_email = about.user.email_address.or(about.user.display_name);
            self.save_secret(&secret)?;
        }
        progress(AuthEvent::Completed);
        // Deliberately serialize the typed non-secret settings; transient
        // `client_secret` input is never returned for persistence.
        Ok(serde_json::to_value(&parsed)?)
    }
}

impl Connector for GoogleDriveConnector {
    fn descriptor(&self) -> ConnectorDescriptor {
        ConnectorDescriptor {
            id: GOOGLE_DRIVE_ID,
            name: "Google Drive",
            tagline: "Resumable upload into an app-managed BackItUp folder.",
            description: "Uses your own Google OAuth desktop client with PKCE. Tokens are kept in Windows Credential Manager, never in SQLite.",
            icon: ConnectorIcon::GoogleDrive,
            available: true,
            interactive_auth: true,
        }
    }

    fn account_label(&self) -> Option<String> {
        self.load_secret().ok().flatten()?.account_email
    }

    fn status(&self, settings: &serde_json::Value, _enabled: bool) -> ConnectorStatus {
        let parsed = parse_settings(settings).unwrap_or_default();
        self.status_from(&parsed)
    }

    fn connect(
        &self,
        settings: &serde_json::Value,
        progress: &mut dyn FnMut(AuthEvent),
    ) -> Result<serde_json::Value, ConnectorError> {
        self.connect_interactive(settings, progress, &mut |url| open_browser(url))
    }

    fn test(&self, settings: &serde_json::Value) -> Result<String, ConnectorError> {
        let parsed = parse_settings(settings)?;
        let token = self.access_token(&parsed)?;
        let about = self.fetch_about(&parsed, &token)?;
        Ok(match about.user.email_address {
            Some(email) => format!("Connected to Google Drive as {email}"),
            None => "Connected to Google Drive".into(),
        })
    }

    fn upload(
        &self,
        request: &UploadRequest,
        cancel: &CancelFlag,
        progress: Arc<dyn Fn(TransferProgress) + Send + Sync>,
    ) -> Result<UploadReceipt, ConnectorError> {
        let settings = parse_settings(&request.settings)?;
        validate_remote_name(&request.remote_name)?;
        let source_meta = std::fs::metadata(&request.source)?;
        if !source_meta.is_file() {
            return Err(ConnectorError::Config(format!(
                "latest backup is not a regular file: {}",
                request.source.display()
            )));
        }
        let total = source_meta.len();
        let remote = request.remote_name.clone();
        let emit = |phase: &'static str,
                    done: u64,
                    progress: &Arc<dyn Fn(TransferProgress) + Send + Sync>| {
            (progress)(TransferProgress {
                phase,
                bytes_done: done,
                bytes_total: total,
                current_file: Some(remote.clone()),
                message: None,
            });
        };
        cancel.checkpoint()?;
        emit("Preparing", 0, &progress);
        let token = self.access_token(&settings)?;
        let folder_id = self.ensure_folder(&settings, &token)?;
        let existing = self.find_existing(&settings, &token, &folder_id, &remote)?;
        cancel.checkpoint()?;

        let metadata = if existing.is_some() {
            serde_json::json!({"name": remote})
        } else {
            serde_json::json!({
                "name": remote,
                "parents": [folder_id],
                "description": "BackItUp backup archive"
            })
        };
        let mime = mime_type(&remote);
        let fields = "id,name,size,webViewLink";
        let (method, url) = match existing.as_ref().and_then(|file| file.id.as_deref()) {
            Some(file_id) => (
                // Drive v3 replaces a file with PATCH; PUT is answered with 404.
                Method::PATCH,
                format!(
                    "{}/files/{}?uploadType=resumable&fields={fields}",
                    settings.upload_base(),
                    file_id
                ),
            ),
            None => (
                Method::POST,
                format!(
                    "{}/files?uploadType=resumable&fields={fields}",
                    settings.upload_base()
                ),
            ),
        };
        let response = self
            .http
            .request(method, url)
            .bearer_auth(&token)
            .header(CONTENT_TYPE, "application/json; charset=utf-8")
            .header("X-Upload-Content-Type", mime)
            .header("X-Upload-Content-Length", total.to_string())
            .body(metadata.to_string())
            .send()?;
        let response = ensure_success(response)?;
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| ConnectorError::Remote {
                status: response.status().as_u16(),
                message: "Google Drive did not return a resumable upload URL".into(),
            })?;
        let location = url::Url::parse(settings.upload_base())?.join(location)?;
        let file = File::open(&request.source)?;
        let reader = ProgressReader {
            file,
            cancel: cancel.clone(),
            progress: Arc::clone(&progress),
            remote_name: remote.clone(),
            total,
            done: 0,
            last_emit: Instant::now() - PROGRESS_INTERVAL,
        };
        emit("Uploading", 0, &progress);
        let upload_result = self
            .http
            .put(location)
            .bearer_auth(&token)
            .header(CONTENT_TYPE, mime)
            .header(CONTENT_LENGTH, total.to_string())
            .body(Body::sized(reader, total))
            .send();
        let response = match upload_result {
            Ok(response) => response,
            Err(_err) if cancel.is_cancelled() => return Err(ConnectorError::Cancelled),
            Err(err) => return Err(ConnectorError::Http(err)),
        };
        let response = ensure_success(response)?;
        let uploaded: DriveFile = response.json()?;
        let id = uploaded.id.ok_or_else(|| ConnectorError::Remote {
            status: 200,
            message: "Google Drive did not return the uploaded file id".into(),
        })?;
        emit("Finishing", total, &progress);
        Ok(UploadReceipt {
            remote_id: Some(id),
            remote_url: uploaded.web_view_link,
            bytes_sent: total,
            sha256: None,
            provider_message: Some(format!(
                "Uploaded {} to Google Drive",
                uploaded.name.unwrap_or(remote)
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
        let settings = parse_settings(settings)?;
        let token = self.access_token(&settings)?;
        let folder_id = self.ensure_folder(&settings, &token)?;
        let query = format!(
            "'{}' in parents and trashed = false",
            escape_query_value(&folder_id)
        );
        let mut files = Vec::new();
        let mut page = String::new();
        loop {
            let mut params = vec![
                ("q", query.as_str()),
                ("spaces", "drive"),
                ("fields", "nextPageToken,files(id,name)"),
                ("pageSize", "1000"),
            ];
            if !page.is_empty() {
                params.push(("pageToken", page.as_str()));
            }
            let response = self
                .http
                .get(format!("{}/files", settings.api_base()))
                .bearer_auth(&token)
                .query(&params)
                .send()?;
            let list: DriveFileList = ensure_success(response)?.json()?;
            files.extend(
                list.files
                    .into_iter()
                    .filter_map(|file| Some((file.name?, file.id?))),
            );
            match list.next_page_token {
                Some(next) => page = next,
                None => break,
            }
        }
        // Deleted outright: the trash would still count against the quota.
        for id in expired_versions(files, base, current, keep) {
            let response = self
                .http
                .delete(format!("{}/files/{id}", settings.api_base()))
                .bearer_auth(&token)
                .send()?;
            ensure_success(response)?;
        }
        Ok(())
    }

    fn disconnect(&self, settings: &serde_json::Value) -> Result<(), ConnectorError> {
        let parsed = parse_settings(settings).unwrap_or_default();
        if let Some(secret) = self.load_secret()? {
            let token = secret
                .refresh_token
                .or(secret.access_token)
                .unwrap_or_default();
            if !token.is_empty() {
                let _ = self
                    .http
                    .post(parsed.revoke_url())
                    .timeout(Duration::from_secs(15))
                    .form(&[("token", token.as_str())])
                    .send();
            }
        }
        self.vault.delete(&Self::vault_key())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemoryVault;

    #[test]
    fn settings_defaults_and_overrides() {
        let defaults = GoogleSettings::default();
        assert_eq!(defaults.authorize_url(), DEFAULT_AUTHORIZE_URL);
        assert_eq!(defaults.token_url(), DEFAULT_TOKEN_URL);
        assert_eq!(defaults.api_base(), DEFAULT_API_BASE);
        assert_eq!(defaults.upload_base(), DEFAULT_UPLOAD_BASE);
        assert_eq!(defaults.revoke_url(), DEFAULT_REVOKE_URL);
        let overridden = GoogleSettings {
            authorize_url: Some("http://localhost/auth".into()),
            token_url: Some("http://localhost/token".into()),
            api_base: Some("http://localhost/api/".into()),
            upload_base: Some("http://localhost/upload/".into()),
            revoke_url: Some("http://localhost/revoke".into()),
            ..Default::default()
        };
        assert_eq!(overridden.authorize_url(), "http://localhost/auth");
        assert_eq!(overridden.token_url(), "http://localhost/token");
        assert_eq!(overridden.api_base(), "http://localhost/api");
        assert_eq!(overridden.upload_base(), "http://localhost/upload");
        assert_eq!(overridden.revoke_url(), "http://localhost/revoke");
    }

    #[test]
    fn helpers_cover_pkce_urls_escaping_mime_and_sanitizing() {
        let verifier = "a-verifier";
        assert_eq!(pkce_challenge(verifier).len(), 43);
        assert_ne!(pkce_challenge(verifier), verifier);
        assert_eq!(random_token(24).len(), 32);
        assert_eq!(escape_query_value("Bob's \\ backup"), "Bob\\'s \\\\ backup");
        assert_eq!(mime_type("BACKUP.ZIP"), "application/zip");
        assert_eq!(mime_type("backup.tar.zst"), "application/zstd");
        assert_eq!(mime_type("backup.tar.zstd"), "application/zstd");
        assert_eq!(mime_type("backup.bin"), "application/octet-stream");
        assert_eq!(sanitize_body(" a \n b "), "a b");
        let not_found = reqwest::StatusCode::NOT_FOUND;
        assert_eq!(
            error_message(not_found, "<!DOCTYPE html><title>Error 404</title>"),
            "Not Found"
        );
        assert_eq!(
            error_message(not_found, r#"{"error":{"message":"File not found."}}"#),
            "File not found."
        );
        let long = "x".repeat(600);
        let sanitized = sanitize_body(&long);
        assert_eq!(sanitized.chars().count(), 501);
        let settings = GoogleSettings {
            client_id: "client id".into(),
            ..Default::default()
        };
        let url = build_authorize_url(
            &settings,
            "http://127.0.0.1:4321",
            "state123",
            &pkce_challenge(verifier),
        )
        .unwrap();
        let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(
            query.get("client_id").map(String::as_str),
            Some("client id")
        );
        assert_eq!(query.get("response_type").map(String::as_str), Some("code"));
        assert_eq!(
            query.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(
            query.get("access_type").map(String::as_str),
            Some("offline")
        );
        assert_eq!(query.get("state").map(String::as_str), Some("state123"));
        assert_eq!(
            query.get("redirect_uri").map(String::as_str),
            Some("http://127.0.0.1:4321")
        );
        assert!(matches!(
            build_authorize_url(
                &GoogleSettings {
                    authorize_url: Some("://bad".into()),
                    ..settings.clone()
                },
                "x",
                "y",
                "z"
            ),
            Err(ConnectorError::Url(_))
        ));
    }

    #[test]
    fn status_handles_every_credential_state() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path();
        let vault = Arc::new(MemoryVault::new());
        let connector = GoogleDriveConnector::new(vault.clone()).unwrap();
        assert_eq!(connector.descriptor().id, GOOGLE_DRIVE_ID);
        let empty = connector.status(&serde_json::json!({}), false);
        assert!(!empty.configured && !empty.connected);
        let settings = serde_json::json!({"client_id": "cid"});
        let missing = connector.status(&settings, false);
        assert!(!missing.configured);
        let secret = GoogleSecret {
            client_id: "cid".into(),
            client_secret: Some("sec".into()),
            refresh_token: Some("refresh".into()),
            account_email: Some("person@example.com".into()),
            ..Default::default()
        };
        connector.save_secret(&secret).unwrap();
        let connected = connector.status(&settings, true);
        assert!(connected.configured && connected.connected);
        assert_eq!(connected.detail, "person@example.com");
        connector
            .save_secret(&GoogleSecret {
                account_email: None,
                ..secret.clone()
            })
            .unwrap();
        assert_eq!(
            connector.status(&settings, true).detail,
            "Google Drive is authorized."
        );
        connector
            .save_secret(&GoogleSecret {
                refresh_token: None,
                account_email: None,
                ..secret.clone()
            })
            .unwrap();
        let client_only = connector.status(&settings, true);
        assert!(client_only.configured && !client_only.connected);
        assert_eq!(
            connector
                .status(&serde_json::json!({"client_id": "other"}), false)
                .configured,
            false
        );
        vault
            .set(&GoogleDriveConnector::vault_key(), "not json")
            .unwrap();
        let broken = connector.status(&settings, false);
        assert!(broken.configured && !broken.connected);
        assert!(broken.detail.starts_with("Credential vault unavailable"));
        let _ = db_path;
    }

    #[test]
    fn missing_credentials_and_transient_secret_validation() {
        let connector = GoogleDriveConnector::new(Arc::new(MemoryVault::new())).unwrap();
        assert!(matches!(
            connector.connect(&serde_json::json!({}), &mut |_| {}),
            Err(ConnectorError::Config(_))
        ));
        assert!(matches!(
            connector.connect(&serde_json::json!({"client_id": "cid"}), &mut |_| {}),
            Err(ConnectorError::Config(_))
        ));
        let err = connector.upload(
            &UploadRequest {
                source: std::path::PathBuf::from("missing.zip"),
                remote_name: "../bad.zip".into(),
                settings: serde_json::json!({"client_id": "cid"}),
            },
            &CancelFlag::new(),
            Arc::new(|_| {}),
        );
        assert!(matches!(err, Err(ConnectorError::Config(_))));
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("backup.zip");
        std::fs::write(&source, b"zip").unwrap();
        let err = connector.upload(
            &UploadRequest {
                source: dir.path().to_path_buf(),
                remote_name: "backup.zip".into(),
                settings: serde_json::json!({"client_id": "cid"}),
            },
            &CancelFlag::new(),
            Arc::new(|_| {}),
        );
        assert!(matches!(err, Err(ConnectorError::Config(_))));
        assert!(connector.disconnect(&serde_json::json!({})).is_ok());
    }

    #[test]
    fn auth_events_have_messages() {
        for event in [
            AuthEvent::OpeningBrowser,
            AuthEvent::WaitingForCallback,
            AuthEvent::ExchangingCode,
            AuthEvent::Completed,
        ] {
            assert!(!event.message().is_empty());
        }
    }
}

#[cfg(test)]
#[path = "google_drive_mock_tests.rs"]
mod mock_tests;
