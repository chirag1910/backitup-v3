//! The part of signing in that is the same for every cloud: open the browser and
//! wait on this PC for it to come back with a code.

use crate::ConnectorError;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const AUTH_TIMEOUT: Duration = Duration::from_secs(180);

pub(crate) fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

pub(crate) fn random_token(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buffer);
    URL_SAFE_NO_PAD.encode(buffer)
}

pub(crate) fn open_browser(url: &str) -> Result<(), ConnectorError> {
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

/// Wait for the browser to return to `listener` with the code for `state`.
/// The listener must already be non-blocking.
pub(crate) fn wait_for_code(
    listener: &TcpListener,
    state: &str,
    who: &str,
) -> Result<String, ConnectorError> {
    let deadline = Instant::now() + AUTH_TIMEOUT;
    let code = loop {
        if Instant::now() >= deadline {
            return Err(ConnectorError::Auth(format!(
                "{who} sign-in timed out after 3 minutes. Try connecting again."
            )));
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
                        "{who} sign-in was declined ({error})"
                    )));
                }
                if returned_state.as_deref() != Some(state) {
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
                    "Sign-in is complete. You can close this tab and return to BackItUp.",
                );
                break code;
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => return Err(ConnectorError::Io(err)),
        }
    };
    Ok(code)
}
