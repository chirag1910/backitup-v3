use super::*;
use crate::MemoryVault;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Recorded {
    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or(&self.target)
    }
    fn query(&self, key: &str) -> Option<String> {
        let query = self.target.split_once('?')?.1;
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.into_owned())
    }
    fn form(&self, key: &str) -> Option<String> {
        url::form_urlencoded::parse(&self.body)
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.into_owned())
    }
}

struct MockResponse {
    status: u16,
    content_type: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl MockResponse {
    fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            headers: Vec::new(),
            body: serde_json::to_vec(&body).unwrap(),
        }
    }
    fn text(status: u16, body: &str) -> Self {
        Self {
            status,
            content_type: "text/plain",
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }
    fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

struct MockServer {
    base: String,
    address: String,
    recorded: Arc<Mutex<Vec<Recorded>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockServer {
    fn start(handler: impl Fn(&Recorded) -> MockResponse + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let base = format!("http://{address}");
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorded_for_thread = Arc::clone(&recorded);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_thread = Arc::clone(&stop);
        let handler = Arc::new(handler);
        let handle = std::thread::spawn(move || {
            while !stop_for_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // On Windows an accepted socket can inherit the listening
                        // socket's nonblocking mode. A request that arrives in two
                        // TCP segments would then make `read` return WouldBlock and
                        // the mock would drop the connection. Accepted test
                        // connections must block (bounded by the read timeout).
                        if stream.set_nonblocking(false).is_err() {
                            continue;
                        }
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        if let Some(request) = read_request(&mut stream) {
                            recorded_for_thread.lock().unwrap().push(request.clone());
                            let response = handler(&request);
                            write_response(&mut stream, response);
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(4));
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionAborted
                                | std::io::ErrorKind::Interrupted
                        ) =>
                    {
                        // A queued client connection can be aborted before accept
                        // completes. That belongs to one request, not to the mock
                        // server's lifetime.
                        std::thread::sleep(Duration::from_millis(4));
                    }
                    Err(_) => {
                        if stop_for_thread.load(Ordering::SeqCst) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
            }
        });
        Self {
            base,
            address,
            recorded,
            stop,
            handle: Some(handle),
        }
    }

    fn requests(&self) -> Vec<Recorded> {
        self.recorded.lock().unwrap().clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(&self.address);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Option<Recorded> {
    let mut data = Vec::new();
    let mut buffer = [0u8; 8192];
    let header_end;
    loop {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
        if let Some(index) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            header_end = index;
            break;
        }
        if data.len() > 256 * 1024 {
            return None;
        }
    }
    let head = String::from_utf8_lossy(&data[..header_end]).to_string();
    let mut lines = head.lines();
    let request_line = lines.next()?.split_whitespace().collect::<Vec<_>>();
    if request_line.len() < 2 {
        return None;
    }
    let method = request_line[0].to_string();
    let target = request_line[1].to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let content_length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let body_start = header_end + 4;
    while data.len() < body_start + content_length {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        data.extend_from_slice(&buffer[..read]);
    }
    let body = data[body_start..data.len().min(body_start + content_length)].to_vec();
    Some(Recorded {
        method,
        target,
        headers,
        body,
    })
}

fn write_response(stream: &mut TcpStream, response: MockResponse) {
    let reason = match response.status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    let mut head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        response.status,
        response.content_type,
        response.body.len()
    );
    for (name, value) in response.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&response.body);
    let _ = stream.flush();
}

#[derive(Default)]
struct ApiState {
    folder_created: bool,
    uploaded_name: Option<String>,
    folder_creates: usize,
    resumable_creates: usize,
    resumable_updates: usize,
    upload_bytes: usize,
    token_calls: usize,
    revocations: usize,
}

fn drive_handler(
    state: Arc<Mutex<ApiState>>,
) -> impl Fn(&Recorded) -> MockResponse + Send + Sync + 'static {
    move |request| {
        let path = request.path();
        if request.method == "POST" && path == "/token" {
            state.lock().unwrap().token_calls += 1;
            if request.form("grant_type").as_deref() == Some("authorization_code") {
                return MockResponse::json(
                    200,
                    json!({"access_token": "connect-access", "refresh_token": "connect-refresh", "expires_in": 3600}),
                );
            }
            return MockResponse::json(
                200,
                json!({"access_token": "access-1", "refresh_token": "refresh-2", "expires_in": 3600}),
            );
        }
        if request.method == "GET" && path == "/drive/v3/about" {
            return MockResponse::json(
                200,
                json!({"user": {"emailAddress": "backup@example.com", "displayName": "Backup Tester"}}),
            );
        }
        if request.method == "GET" && path == "/drive/v3/files" {
            let q = request.query("q").unwrap_or_default();
            if q.contains("mimeType = 'application/vnd.google-apps.folder'") {
                let created = state.lock().unwrap().folder_created;
                return MockResponse::json(
                    200,
                    json!({"files": if created { json!([{"id": "folder-1", "name": "BackItUp"}]) } else { json!([]) }}),
                );
            }
            if q.contains("in parents") {
                let name = state.lock().unwrap().uploaded_name.clone();
                return MockResponse::json(
                    200,
                    json!({"files": match name {
                        Some(name) => json!([{"id": "file-1", "name": name}]),
                        None => json!([]),
                    }}),
                );
            }
            return MockResponse::json(200, json!({"files": []}));
        }
        if request.method == "POST" && path == "/drive/v3/files" {
            let mut guard = state.lock().unwrap();
            guard.folder_created = true;
            guard.folder_creates += 1;
            return MockResponse::json(200, json!({"id": "folder-1", "name": "BackItUp"}));
        }
        if request.method == "POST" && path == "/upload/drive/v3/files" {
            state.lock().unwrap().resumable_creates += 1;
            return MockResponse::json(200, json!({})).with_header("Location", "/session/create");
        }
        if request.method == "PATCH" && path.starts_with("/upload/drive/v3/files/") {
            state.lock().unwrap().resumable_updates += 1;
            return MockResponse::json(200, json!({})).with_header("Location", "/session/update");
        }
        if request.method == "PUT" && (path == "/session/create" || path == "/session/update") {
            let mut guard = state.lock().unwrap();
            guard.upload_bytes = request.body.len();
            let name = guard
                .uploaded_name
                .clone()
                .unwrap_or_else(|| "Cloud Backup.zip".into());
            guard.uploaded_name = Some(name.clone());
            return MockResponse::json(
                200,
                json!({"id": "file-1", "name": name, "webViewLink": "https://drive.example/file-1"}),
            );
        }
        if request.method == "POST" && path == "/revoke" {
            state.lock().unwrap().revocations += 1;
            return MockResponse::text(200, "revoked");
        }
        MockResponse::text(404, "not found")
    }
}

fn settings_for(base: &str) -> GoogleSettings {
    GoogleSettings {
        client_id: "cid".into(),
        authorize_url: Some(format!("{base}/auth")),
        token_url: Some(format!("{base}/token")),
        api_base: Some(format!("{base}/drive/v3")),
        upload_base: Some(format!("{base}/upload/drive/v3")),
        revoke_url: Some(format!("{base}/revoke")),
        ..Default::default()
    }
}

fn connected_secret() -> GoogleSecret {
    GoogleSecret {
        client_id: "cid".into(),
        client_secret: Some("sec".into()),
        refresh_token: Some("refresh-1".into()),
        ..Default::default()
    }
}

#[test]
fn drive_upload_refreshes_token_creates_folder_uploads_and_then_updates() {
    let state = Arc::new(Mutex::new(ApiState::default()));
    let server = MockServer::start(drive_handler(Arc::clone(&state)));
    let vault = Arc::new(MemoryVault::new());
    let connector = GoogleDriveConnector::new(vault.clone()).unwrap();
    connector.save_secret(&connected_secret()).unwrap();
    let settings = serde_json::to_value(settings_for(&server.base)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("Cloud Backup.zip");
    let first_payload: Vec<u8> = (0..120_000u32).map(|n| (n % 251) as u8).collect();
    fs::write(&source, &first_payload).unwrap();
    let request = UploadRequest {
        source: source.clone(),
        remote_name: "Cloud Backup.zip".into(),
        settings: settings.clone(),
    };
    let phases: Arc<Mutex<Vec<(String, u64, u64)>>> = Arc::new(Mutex::new(Vec::new()));
    let phases_for_progress = Arc::clone(&phases);
    let receipt = connector
        .upload(
            &request,
            &CancelFlag::new(),
            Arc::new(move |progress| {
                phases_for_progress.lock().unwrap().push((
                    progress.phase.to_string(),
                    progress.bytes_done,
                    progress.bytes_total,
                ));
            }),
        )
        .unwrap();
    assert_eq!(receipt.remote_id.as_deref(), Some("file-1"));
    assert_eq!(receipt.bytes_sent, first_payload.len() as u64);
    assert_eq!(
        receipt.remote_url.as_deref(),
        Some("https://drive.example/file-1")
    );
    assert!(receipt
        .provider_message
        .unwrap()
        .contains("Cloud Backup.zip"));
    let progress = phases.lock().unwrap().clone();
    assert!(progress
        .iter()
        .any(|(phase, done, total)| phase == "Preparing"
            && *done == 0
            && *total == first_payload.len() as u64));
    assert!(progress.iter().any(|(phase, _, _)| phase == "Uploading"));
    assert!(progress
        .iter()
        .any(|(phase, done, _)| phase == "Finishing" && *done == first_payload.len() as u64));
    {
        let guard = state.lock().unwrap();
        assert_eq!(guard.token_calls, 1);
        assert_eq!(guard.folder_creates, 1);
        assert_eq!(guard.resumable_creates, 1);
        assert_eq!(guard.resumable_updates, 0);
        assert_eq!(guard.upload_bytes, first_payload.len());
    }
    let stored = connector.load_secret().unwrap().unwrap();
    assert_eq!(stored.refresh_token.as_deref(), Some("refresh-2"));
    assert_eq!(stored.access_token.as_deref(), Some("access-1"));
    assert!(stored.expires_at_ms.unwrap() > now_ms());
    let first_requests = server.requests();
    let folder_create = first_requests
        .iter()
        .find(|r| r.method == "POST" && r.path() == "/drive/v3/files")
        .unwrap();
    let metadata: Value = serde_json::from_slice(&folder_create.body).unwrap();
    assert_eq!(metadata["name"], "BackItUp");
    let initiate = first_requests
        .iter()
        .find(|r| r.method == "POST" && r.path() == "/upload/drive/v3/files")
        .unwrap();
    assert_eq!(
        initiate
            .headers
            .get("x-upload-content-type")
            .map(String::as_str),
        Some("application/zip")
    );
    assert!(
        initiate.headers.get("x-upload-content-length").unwrap()
            == &first_payload.len().to_string()
    );
    let metadata: Value = serde_json::from_slice(&initiate.body).unwrap();
    assert_eq!(metadata["parents"][0], "folder-1");
    let put_session = first_requests
        .iter()
        .find(|r| r.method == "PUT" && r.path() == "/session/create")
        .unwrap();
    assert_eq!(
        put_session.headers.get("authorization").map(String::as_str),
        Some("Bearer access-1")
    );
    assert_eq!(put_session.body.len(), first_payload.len());

    // Second upload updates the same app-managed file instead of duplicating it.
    let second_payload = vec![7u8; 90_000];
    fs::write(&source, &second_payload).unwrap();
    let receipt = connector
        .upload(&request, &CancelFlag::new(), Arc::new(|_| {}))
        .unwrap();
    assert_eq!(receipt.bytes_sent, second_payload.len() as u64);
    {
        let guard = state.lock().unwrap();
        assert_eq!(guard.token_calls, 1, "cached access token should be reused");
        assert_eq!(
            guard.folder_creates, 1,
            "existing BackItUp folder should be reused"
        );
        assert_eq!(guard.resumable_creates, 1);
        assert_eq!(guard.resumable_updates, 1);
        assert_eq!(guard.upload_bytes, second_payload.len());
    }
    let all_requests = server.requests();
    let update_initiate = all_requests
        .iter()
        .find(|r| r.method == "PATCH" && r.path() == "/upload/drive/v3/files/file-1")
        .unwrap();
    assert_eq!(
        update_initiate.query("uploadType").as_deref(),
        Some("resumable")
    );
    let metadata: Value = serde_json::from_slice(&update_initiate.body).unwrap();
    assert_eq!(metadata, json!({"name": "Cloud Backup.zip"}));
    let put_update = all_requests
        .iter()
        .find(|r| r.method == "PUT" && r.path() == "/session/update")
        .unwrap();
    assert_eq!(put_update.body.len(), second_payload.len());

    let message = connector.test(&settings).unwrap();
    assert_eq!(message, "Connected to Google Drive as backup@example.com");
    connector.disconnect(&settings).unwrap();
    assert!(vault
        .get(&GoogleDriveConnector::vault_key())
        .unwrap()
        .is_none());
    assert_eq!(state.lock().unwrap().revocations, 1);
    let err = connector.test(&settings).unwrap_err();
    assert!(err.to_string().contains("not connected"));
}

#[test]
fn drive_upload_reports_remote_errors_and_validates_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("backup.zip");
    fs::write(&source, b"zip bytes").unwrap();

    // API failure while listing folders becomes a readable remote error.
    let server = MockServer::start(|_request| {
        MockResponse::json(403, json!({"error": {"message": "forbidden"}}))
    });
    let vault = Arc::new(MemoryVault::new());
    let connector = GoogleDriveConnector::new(vault.clone()).unwrap();
    connector.save_secret(&connected_secret()).unwrap();
    let settings = serde_json::to_value(settings_for(&server.base)).unwrap();
    // Token refresh is refused by the same mock before Drive is contacted.
    let err = connector.test(&settings).unwrap_err();
    assert!(matches!(err, ConnectorError::Auth(_)));
    assert!(err.to_string().contains("token refresh failed"));
    // Let token refresh succeed, but Drive calls fail with 403.
    let state = Arc::new(Mutex::new(ApiState::default()));
    let server = MockServer::start(move |request| {
        if request.method == "POST" && request.path() == "/token" {
            return MockResponse::json(
                200,
                json!({"access_token": "access-err", "expires_in": 3600}),
            );
        }
        MockResponse::json(403, json!({"error": "forbidden"}))
    });
    let settings = serde_json::to_value(settings_for(&server.base)).unwrap();
    let request = UploadRequest {
        source: source.clone(),
        remote_name: "backup.zip".into(),
        settings: settings.clone(),
    };
    let err = connector
        .upload(&request, &CancelFlag::new(), Arc::new(|_| {}))
        .unwrap_err();
    match err {
        ConnectorError::Remote { status, message } => {
            assert_eq!(status, 403);
            assert!(message.contains("forbidden"));
        }
        other => panic!("expected remote error, got {other}"),
    }
    let err = connector.test(&settings).unwrap_err();
    assert!(matches!(err, ConnectorError::Remote { status: 403, .. }));

    // Input validation.
    let cancelled = CancelFlag::new();
    cancelled.cancel();
    assert!(matches!(
        connector.upload(&request, &cancelled, Arc::new(|_| {})),
        Err(ConnectorError::Cancelled)
    ));
    let mut bad = request.clone();
    bad.remote_name = "../escape.zip".into();
    assert!(matches!(
        connector.upload(&bad, &CancelFlag::new(), Arc::new(|_| {})),
        Err(ConnectorError::Config(_))
    ));
    let mut bad = request.clone();
    bad.source = dir.path().to_path_buf();
    assert!(matches!(
        connector.upload(&bad, &CancelFlag::new(), Arc::new(|_| {})),
        Err(ConnectorError::Config(_))
    ));
    let mut bad = request.clone();
    bad.settings = json!({"client_id": 4});
    assert!(matches!(
        connector.upload(&bad, &CancelFlag::new(), Arc::new(|_| {})),
        Err(ConnectorError::Config(_))
    ));
    assert!(matches!(
        connector.upload(
            &UploadRequest {
                source: "does-not-exist.zip".into(),
                remote_name: "backup.zip".into(),
                settings: json!({"client_id": "cid"}),
            },
            &CancelFlag::new(),
            Arc::new(|_| {}),
        ),
        Err(ConnectorError::Io(_))
    ));
    let _ = state;
}

#[test]
fn drive_access_token_reports_missing_mismatched_and_unrefreshable_credentials() {
    let connector = GoogleDriveConnector::new(Arc::new(MemoryVault::new())).unwrap();
    let settings = GoogleSettings {
        client_id: "cid".into(),
        ..Default::default()
    };
    assert!(matches!(
        connector.access_token(&settings),
        Err(ConnectorError::Auth(_))
    ));
    // Secret belongs to a different client id.
    connector
        .save_secret(&GoogleSecret {
            client_id: "other".into(),
            client_secret: Some("sec".into()),
            refresh_token: Some("refresh".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(connector
        .access_token(&settings)
        .unwrap_err()
        .to_string()
        .contains("client changed"));
    // Same client id but no refresh token.
    connector
        .save_secret(&GoogleSecret {
            client_id: "cid".into(),
            client_secret: Some("sec".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(connector
        .access_token(&settings)
        .unwrap_err()
        .to_string()
        .contains("connected again"));
    // Valid cached access token avoids a network call entirely.
    connector
        .save_secret(&GoogleSecret {
            client_id: "cid".into(),
            client_secret: None,
            refresh_token: Some("refresh".into()),
            access_token: Some("cached".into()),
            expires_at_ms: Some(now_ms() + 3_600_000),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(connector.access_token(&settings).unwrap(), "cached");
}

fn browser_callback(
    url: &str,
    state_override: Option<&str>,
    error: Option<&str>,
) -> (String, String) {
    let parsed = url::Url::parse(url).unwrap();
    let pairs: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    assert_eq!(
        pairs.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(
        pairs.get("access_type").map(String::as_str),
        Some("offline")
    );
    let redirect = pairs.get("redirect_uri").unwrap().clone();
    let state = state_override
        .unwrap_or_else(|| pairs.get("state").unwrap())
        .to_string();
    let callback = if let Some(error) = error {
        format!("/?error={error}&state={state}")
    } else {
        format!("/?code=test-code&state={state}")
    };
    let redirect_url = url::Url::parse(&redirect).unwrap();
    let address = format!(
        "{}:{}",
        redirect_url.host_str().unwrap(),
        redirect_url.port().unwrap()
    );
    let mut stream = TcpStream::connect(address).unwrap();
    let request =
        format!("GET {callback} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    // Write the callback and close without waiting for the HTML response, just
    // as a browser navigation is queued while the auth server starts polling.
    stream.write_all(request.as_bytes()).unwrap();
    drop(stream);
    (redirect, pairs.get("state").unwrap().clone())
}

#[test]
fn drive_connect_interactive_exchanges_pkce_code_and_saves_only_sanitized_settings() {
    let state = Arc::new(Mutex::new(ApiState::default()));
    let server = MockServer::start(drive_handler(Arc::clone(&state)));
    let vault = Arc::new(MemoryVault::new());
    let connector = GoogleDriveConnector::new(vault.clone()).unwrap();
    let base = settings_for(&server.base);
    let input = json!({
        "client_id": base.client_id,
        "authorize_url": base.authorize_url,
        "token_url": base.token_url,
        "api_base": base.api_base,
        "upload_base": base.upload_base,
        "revoke_url": base.revoke_url,
        "client_secret": "sec"
    });
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_for_progress = Arc::clone(&events);
    let mut redirect_uri = String::new();
    let mut opener = |url: &str| -> Result<(), ConnectorError> {
        let (redirect, _state) = browser_callback(url, None, None);
        redirect_uri = redirect;
        Ok(())
    };
    let saved = connector
        .connect_interactive(
            &input,
            &mut |event| events_for_progress.lock().unwrap().push(event),
            &mut opener,
        )
        .unwrap();
    assert!(saved.get("client_secret").is_none());
    assert_eq!(saved["client_id"], "cid");
    assert_eq!(
        events.lock().unwrap().as_slice(),
        [
            AuthEvent::OpeningBrowser,
            AuthEvent::WaitingForCallback,
            AuthEvent::ExchangingCode,
            AuthEvent::Completed
        ]
    );
    let secret = connector.load_secret().unwrap().unwrap();
    assert_eq!(secret.refresh_token.as_deref(), Some("connect-refresh"));
    assert_eq!(secret.access_token.as_deref(), Some("connect-access"));
    assert_eq!(secret.client_secret.as_deref(), Some("sec"));
    assert_eq!(secret.account_email.as_deref(), Some("backup@example.com"));
    assert!(connector.status(&saved, true).connected);
    assert_eq!(connector.status(&saved, true).detail, "backup@example.com");
    let requests = server.requests();
    let exchange = requests
        .iter()
        .find(|r| {
            r.method == "POST"
                && r.path() == "/token"
                && r.form("grant_type").as_deref() == Some("authorization_code")
        })
        .unwrap();
    assert_eq!(exchange.form("code").as_deref(), Some("test-code"));
    assert_eq!(exchange.form("client_id").as_deref(), Some("cid"));
    assert_eq!(exchange.form("client_secret").as_deref(), Some("sec"));
    assert!(exchange.form("code_verifier").unwrap().len() > 20);
    assert!(exchange
        .form("redirect_uri")
        .unwrap()
        .starts_with("http://127.0.0.1:"));
    assert!(!redirect_uri.is_empty());
    let about = requests
        .iter()
        .find(|r| r.path() == "/drive/v3/about")
        .unwrap();
    assert_eq!(
        about.headers.get("authorization").map(String::as_str),
        Some("Bearer connect-access")
    );
}

#[test]
fn drive_connect_interactive_handles_cancelled_state_mismatch_and_browser_failure() {
    let server = MockServer::start(drive_handler(Arc::new(Mutex::new(ApiState::default()))));
    let vault = Arc::new(MemoryVault::new());
    let connector = GoogleDriveConnector::new(vault).unwrap();
    let base = settings_for(&server.base);
    let input = json!({
        "client_id": base.client_id,
        "authorize_url": base.authorize_url,
        "token_url": base.token_url,
        "api_base": base.api_base,
        "upload_base": base.upload_base,
        "client_secret": "sec"
    });
    // User declines in the browser.
    let err = connector
        .connect_interactive(&input, &mut |_| {}, &mut |url| {
            let _ = browser_callback(url, None, Some("access_denied"));
            Ok(())
        })
        .unwrap_err();
    assert!(err.to_string().contains("declined"));
    // CSRF state mismatch.
    let err = connector
        .connect_interactive(&input, &mut |_| {}, &mut |url| {
            let _ = browser_callback(url, Some("wrong-state"), None);
            Ok(())
        })
        .unwrap_err();
    assert!(err.to_string().contains("state mismatch"));
    // Browser launch failure is reported as Auth.
    let err = connector
        .connect_interactive(&input, &mut |_| {}, &mut |_| {
            Err(ConnectorError::Auth("no browser".into()))
        })
        .unwrap_err();
    assert!(err.to_string().contains("no browser"));
    // Missing client id and missing secret are configuration errors.
    assert!(matches!(
        connector.connect_interactive(&json!({}), &mut |_| {}, &mut |_| Ok(())),
        Err(ConnectorError::Config(_))
    ));
    let fresh = GoogleDriveConnector::new(Arc::new(MemoryVault::new())).unwrap();
    assert!(matches!(
        fresh.connect_interactive(&json!({"client_id": "cid"}), &mut |_| {}, &mut |_| Ok(())),
        Err(ConnectorError::Config(_))
    ));
}

#[test]
fn drive_connect_requires_refresh_token_from_google_or_previous_grant() {
    // Mock returns an access token without a refresh token for the code exchange.
    let server = MockServer::start(|request| {
        if request.method == "POST" && request.path() == "/token" {
            return MockResponse::json(
                200,
                json!({"access_token": "only-access", "expires_in": 3600}),
            );
        }
        MockResponse::text(404, "not found")
    });
    let vault = Arc::new(MemoryVault::new());
    let connector = GoogleDriveConnector::new(vault).unwrap();
    let base = settings_for(&server.base);
    let input = json!({
        "client_id": base.client_id,
        "authorize_url": base.authorize_url,
        "token_url": base.token_url,
        "api_base": base.api_base,
        "upload_base": base.upload_base,
        "client_secret": "sec"
    });
    let err = connector
        .connect_interactive(&input, &mut |_| {}, &mut |url| {
            let _ = browser_callback(url, None, None);
            Ok(())
        })
        .unwrap_err();
    assert!(err.to_string().contains("did not return a refresh token"));
}

#[test]
fn progress_reader_emits_progress_and_observes_cancellation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.bin");
    fs::write(&path, vec![3u8; 100_000]).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let events_clone = Arc::clone(&events);
    let cancel = CancelFlag::new();
    let mut reader = ProgressReader {
        file: File::open(&path).unwrap(),
        cancel: cancel.clone(),
        progress: Arc::new(move |progress| events_clone.lock().unwrap().push(progress)),
        remote_name: "data.bin".into(),
        total: 100_000,
        done: 0,
        last_emit: Instant::now() - PROGRESS_INTERVAL,
    };
    let mut buffer = [0u8; 4096];
    let mut total = 0usize;
    loop {
        let read = reader.read(&mut buffer).unwrap();
        if read == 0 {
            break;
        }
        total += read;
    }
    assert_eq!(total, 100_000);
    let recorded = events.lock().unwrap();
    assert!(!recorded.is_empty());
    assert_eq!(recorded.last().unwrap().bytes_done, 100_000);
    assert_eq!(recorded.last().unwrap().phase, "Uploading");
    cancel.cancel();
    let err = reader.read(&mut buffer).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Other);
}

#[test]
fn token_and_refresh_edge_cases_cover_rotation_and_empty_optional_fields() {
    let server = MockServer::start(|request| {
        if request.method == "POST" && request.path() == "/token" {
            // Omit refresh_token and expires_in; token rotation is optional.
            return MockResponse::json(200, json!({"access_token": "plain-access"}));
        }
        if request.path() == "/drive/v3/about" {
            return MockResponse::json(200, json!({"user": {"displayName": "No Email"}}));
        }
        MockResponse::text(404, "not found")
    });
    let vault = Arc::new(MemoryVault::new());
    let connector = GoogleDriveConnector::new(vault).unwrap();
    connector
        .save_secret(&GoogleSecret {
            client_id: "cid".into(),
            client_secret: None,
            refresh_token: Some("refresh".into()),
            ..Default::default()
        })
        .unwrap();
    let settings = serde_json::to_value(settings_for(&server.base)).unwrap();
    let message = connector.test(&settings).unwrap();
    assert_eq!(message, "Connected to Google Drive");
    let stored = connector.load_secret().unwrap().unwrap();
    assert_eq!(stored.access_token.as_deref(), Some("plain-access"));
    assert_eq!(stored.refresh_token.as_deref(), Some("refresh"));
    // Disconnect with no token stored is still safe.
    connector
        .save_secret(&GoogleSecret {
            client_id: "cid".into(),
            ..Default::default()
        })
        .unwrap();
    connector.disconnect(&settings).unwrap();
}

#[test]
fn drive_prune_deletes_only_the_oldest_dated_copies() {
    let server = MockServer::start(|request| {
        if request.method == "POST" && request.path() == "/token" {
            return MockResponse::json(200, json!({"access_token": "a", "expires_in": 3600}));
        }
        if request.method == "DELETE" {
            return MockResponse::text(204, "");
        }
        let q = request.query("q").unwrap_or_default();
        if q.contains("mimeType") {
            return MockResponse::json(200, json!({"files": [{"id": "folder-1"}]}));
        }
        if request.query("pageToken").is_none() {
            return MockResponse::json(
                200,
                json!({"nextPageToken": "2", "files": [
                    {"id": "new", "name": "Cloud 20261228-090000.zip"},
                    {"id": "old", "name": "Cloud 20261226-090000.zip"}
                ]}),
            );
        }
        MockResponse::json(
            200,
            json!({"files": [
                {"id": "mid", "name": "Cloud 20261227-090000.zip"},
                {"id": "plain", "name": "Cloud.zip"}
            ]}),
        )
    });
    let vault = Arc::new(MemoryVault::new());
    let connector = GoogleDriveConnector::new(vault).unwrap();
    connector.save_secret(&connected_secret()).unwrap();
    let settings = serde_json::to_value(settings_for(&server.base)).unwrap();
    connector
        .prune(&settings, "Cloud", "Cloud 20261228-090000.zip", 2)
        .unwrap();
    let deleted: Vec<String> = server
        .requests()
        .iter()
        .filter(|request| request.method == "DELETE")
        .map(|request| request.path().to_string())
        .collect();
    // The undated copy from an older version counts as the oldest.
    assert_eq!(deleted, ["/drive/v3/files/old", "/drive/v3/files/plain"]);
}

#[test]
fn a_full_drive_is_recognised_and_makes_room_only_when_that_helps() {
    let server = MockServer::start(|request| {
        if request.method == "POST" && request.path() == "/token" {
            return MockResponse::json(200, json!({"access_token": "a", "expires_in": 3600}));
        }
        if request.method == "DELETE" {
            return MockResponse::text(204, "");
        }
        if request.path() == "/drive/v3/about" {
            // 5 bytes over what the account may hold.
            return MockResponse::json(
                200,
                json!({"storageQuota": {"limit": "100", "usage": "105"}}),
            );
        }
        if request.method == "POST" {
            return MockResponse::json(
                403,
                json!({"error": {"message": "The user's Drive storage quota has been exceeded.",
                    "errors": [{"reason": "storageQuotaExceeded"}]}}),
            );
        }
        let q = request.query("q").unwrap_or_default();
        if q.contains("mimeType") {
            return MockResponse::json(200, json!({"files": [{"id": "folder-1"}]}));
        }
        if q.contains("name = ") {
            return MockResponse::json(200, json!({"files": []}));
        }
        MockResponse::json(
            200,
            json!({"files": [
                {"id": "new", "name": "Cloud 20261228-090000.zip", "size": "40"},
                {"id": "old", "name": "Cloud 20261226-090000.zip", "size": "40"}
            ]}),
        )
    });
    let connector = GoogleDriveConnector::new(Arc::new(MemoryVault::new())).unwrap();
    connector.save_secret(&connected_secret()).unwrap();
    let settings = serde_json::to_value(settings_for(&server.base)).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("a.zip");
    std::fs::write(&source, b"data").unwrap();
    let request = UploadRequest {
        source,
        remote_name: "Cloud 20261229-090000.zip".into(),
        settings: settings.clone(),
    };
    let err = connector
        .upload(&request, &CancelFlag::new(), Arc::new(|_| {}))
        .unwrap_err();
    assert!(matches!(err, ConnectorError::Full { .. }), "{err}");

    let make_room = |needed| {
        let mut removed = Vec::new();
        let worth = connector
            .make_room(
                &settings,
                "Cloud",
                &request.remote_name,
                needed,
                None,
                &mut |name| removed.push(name.to_string()),
            )
            .unwrap();
        (worth, removed)
    };
    // Only the older one can go: 40 - 5 = 35 bytes of room.
    assert_eq!(make_room(36), (false, vec![]));
    assert!(server.requests().iter().all(|one| one.method != "DELETE"));
    let old = "Cloud 20261226-090000.zip".to_string();
    assert_eq!(make_room(35), (true, vec![old]));
}
