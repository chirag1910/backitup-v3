//! OneDrive against a stand-in for Microsoft on this PC.

use super::*;
use crate::MemoryVault;
use serde_json::{json, Value};
use std::io::Write;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug)]
struct Seen {
    method: String,
    target: String,
    headers: String,
    body: Vec<u8>,
}

type Answer = dyn Fn(&Seen, &str) -> (u16, Value) + Send + Sync;

struct Server {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn read_request(stream: &mut TcpStream) -> Option<Seen> {
    let mut data = Vec::new();
    let mut buffer = [0; 65536];
    let head = loop {
        if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        let read = stream.read(&mut buffer).ok().filter(|n| *n > 0)?;
        data.extend_from_slice(&buffer[..read]);
    };
    let headers = String::from_utf8_lossy(&data[..head]).to_ascii_lowercase();
    let length: usize = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);
    while data.len() < head + length {
        let read = stream.read(&mut buffer).ok().filter(|n| *n > 0)?;
        data.extend_from_slice(&buffer[..read]);
    }
    let first = String::from_utf8_lossy(&data[..head]).to_string();
    let mut words = first.split_whitespace();
    Some(Seen {
        method: words.next()?.to_string(),
        target: words.next()?.to_string(),
        headers,
        body: data[head..].to_vec(),
    })
}

impl Server {
    fn start(answer: Box<Answer>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (log, halt, root) = (Arc::clone(&seen), Arc::clone(&stop), base.clone());
        let thread = std::thread::spawn(move || {
            while !halt.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let Some(request) = read_request(&mut stream) else {
                    continue;
                };
                let (status, body) = answer(&request, &root);
                log.lock().unwrap().push(request);
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            base,
            seen,
            stop,
            thread: Some(thread),
        }
    }

    fn settings(&self) -> Value {
        json!({
            "client_id": "app-id",
            "authorize_url": format!("{}/authorize", self.base),
            "token_url": format!("{}/token", self.base),
            "graph_base": format!("{}/graph", self.base),
        })
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn token(n: u32) -> Value {
    json!({
        "access_token": format!("access-{n}"),
        "refresh_token": format!("refresh-{n}"),
        "expires_in": 3600
    })
}

fn connected(vault: &MemoryVault) -> OneDriveConnector {
    let connector = OneDriveConnector::new(Arc::new(vault.clone())).unwrap();
    connector
        .save_secret(&Secret {
            client_id: "app-id".into(),
            refresh_token: "refresh-0".into(),
            account: Some("me@example.com".into()),
        })
        .unwrap();
    connector
}

fn quiet() -> Arc<dyn Fn(TransferProgress) + Send + Sync> {
    Arc::new(|_| {})
}

#[test]
fn long_sign_ins_are_stored_in_pieces_and_leave_no_old_tail() {
    let vault = MemoryVault::new();
    let connector = OneDriveConnector::new(Arc::new(vault.clone())).unwrap();
    let mut secret = Secret {
        client_id: "app-id".into(),
        refresh_token: "r".repeat(3000),
        account: None,
    };
    connector.save_secret(&secret).unwrap();
    assert!(vault.get(&OneDriveConnector::key(2)).unwrap().is_some());
    let first = vault.get(&OneDriveConnector::key(0)).unwrap().unwrap();
    assert_eq!(first.len(), VAULT_PIECE);
    assert_eq!(
        connector.load_secret().unwrap().unwrap().refresh_token,
        secret.refresh_token
    );
    secret.refresh_token = "short".into();
    connector.save_secret(&secret).unwrap();
    assert_eq!(vault.get(&OneDriveConnector::key(1)).unwrap(), None);
    assert_eq!(
        connector.load_secret().unwrap().unwrap().refresh_token,
        "short"
    );
    connector.disconnect(&json!({})).unwrap();
    assert!(connector.load_secret().unwrap().is_none());
}

#[test]
fn signing_in_keeps_the_token_out_of_the_settings() {
    let server = Server::start(Box::new(|request, _| {
        if request.target.starts_with("/token") {
            (200, token(1))
        } else {
            (200, json!({"userPrincipalName": "me@example.com"}))
        }
    }));
    let vault = MemoryVault::new();
    let connector = OneDriveConnector::new(Arc::new(vault)).unwrap();
    let saved = connector
        .connect_with(&server.settings(), &mut |_| {}, &mut |url| {
            // Play the browser: come back with a code.
            let url = url::Url::parse(url).unwrap();
            let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
            assert_eq!(query["scope"], SCOPE);
            let redirect = url::Url::parse(&query["redirect_uri"]).unwrap();
            assert_eq!(redirect.host_str(), Some("localhost"));
            let port = redirect.port().unwrap();
            let state = query["state"].clone();
            std::thread::spawn(move || {
                let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
                write!(
                    stream,
                    "GET /?code=abc&state={state} HTTP/1.1\r\nHost: x\r\n\r\n"
                )
                .unwrap();
                let _ = stream.read_to_end(&mut Vec::new());
            });
            Ok(())
        })
        .unwrap();
    assert!(!saved.to_string().contains("refresh-1"));
    let status = connector.status(&saved, true);
    assert!(status.connected);
    assert_eq!(status.detail, "me@example.com");
    let form = String::from_utf8_lossy(&server.seen()[0].body).to_string();
    assert!(form.contains("code=abc") && form.contains("code_verifier="));
    assert!(!form.contains("client_secret"));
}

#[test]
fn a_large_file_goes_up_in_parts_and_a_failed_part_is_sent_again() {
    let failed = AtomicBool::new(false);
    let total = CHUNK + 1000;
    let server = Server::start(Box::new(move |request, base| {
        if request.target.starts_with("/token") {
            (200, token(1))
        } else if request.target.ends_with("createUploadSession") {
            (200, json!({"uploadUrl": format!("{base}/session")}))
        } else if request.method == "GET" {
            (200, json!({"nextExpectedRanges": [format!("{CHUNK}-")]}))
        } else if request.headers.contains("content-range: bytes 0-") {
            (202, json!({"nextExpectedRanges": [format!("{CHUNK}-")]}))
        } else if !failed.swap(true, Ordering::SeqCst) {
            (503, json!({}))
        } else {
            (201, json!({"id": "item-1", "name": "A b#.zip"}))
        }
    }));
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("a.zip");
    std::fs::write(&source, vec![7u8; total as usize]).unwrap();
    let vault = MemoryVault::new();
    let connector = connected(&vault);
    let receipt = connector
        .upload(
            &UploadRequest {
                source,
                remote_name: "A b#.zip".into(),
                settings: server.settings(),
            },
            &CancelFlag::new(),
            quiet(),
        )
        .unwrap();
    assert_eq!(receipt.remote_id.as_deref(), Some("item-1"));
    assert_eq!(receipt.bytes_sent, total);

    let seen = server.seen();
    assert!(seen
        .iter()
        .any(|r| r.target.contains("approot:/A%20b%23.zip:/")));
    let parts: Vec<_> = seen.iter().filter(|r| r.method == "PUT").collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[2].body.len(), 1000);
    // The upload address must not be given the account's token.
    assert!(parts.iter().all(|r| !r.headers.contains("authorization:")));
    // The new refresh token replaced the old one.
    assert_eq!(
        connector.load_secret().unwrap().unwrap().refresh_token,
        "refresh-1"
    );
}

#[test]
fn a_refused_upload_says_why_and_is_cleaned_up() {
    let server = Server::start(Box::new(|request, base| {
        if request.target.starts_with("/token") {
            (200, token(1))
        } else if request.target.ends_with("createUploadSession") {
            (200, json!({"uploadUrl": format!("{base}/session")}))
        } else if request.method == "PUT" {
            (507, json!({"error": {"message": "Insufficient space"}}))
        } else {
            (200, json!({}))
        }
    }));
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("a.zip");
    std::fs::write(&source, b"data").unwrap();
    let error = connected(&MemoryVault::new())
        .upload(
            &UploadRequest {
                source,
                remote_name: "a.zip".into(),
                settings: server.settings(),
            },
            &CancelFlag::new(),
            quiet(),
        )
        .unwrap_err();
    assert!(error.to_string().contains("Insufficient space"), "{error}");
    assert!(server.seen().iter().any(|r| r.method == "DELETE"));
}

#[test]
fn only_the_oldest_copies_are_removed() {
    let server = Server::start(Box::new(|request, base| {
        if request.target.starts_with("/token") {
            (200, token(1))
        } else if request.method == "DELETE" {
            (204, json!({}))
        } else if request.target.contains("page=2") {
            (
                200,
                json!({"value": [{"id": "old", "name": "Cloud 20261201-090000.zip"}]}),
            )
        } else {
            (
                200,
                json!({
                    "value": [
                        {"id": "new", "name": "Cloud 20261229-090000.zip"},
                        {"id": "mid", "name": "Cloud 20261228-090000.zip"},
                        {"id": "other", "name": "photo.jpg"}
                    ],
                    "@odata.nextLink": format!("{base}/graph/children?page=2")
                }),
            )
        }
    }));
    connected(&MemoryVault::new())
        .prune(&server.settings(), "Cloud", "Cloud 20261229-090000.zip", 2)
        .unwrap();
    let deleted: Vec<_> = server
        .seen()
        .into_iter()
        .filter(|r| r.method == "DELETE")
        .map(|r| r.target)
        .collect();
    assert_eq!(deleted, ["/graph/me/drive/items/old"]);
}
