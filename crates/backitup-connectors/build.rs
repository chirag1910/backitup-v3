//! Builds the app's Google key in, when there is one: from the environment (CI)
//! or from `secrets/google-client.json`, the file Google Cloud Console gives for
//! a "Desktop app" client. Without either, the app asks for a key file.

use std::path::Path;

const ID: &str = "BACKITUP_GOOGLE_CLIENT_ID";
const SECRET: &str = "BACKITUP_GOOGLE_CLIENT_SECRET";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed={ID}");
    println!("cargo:rerun-if-env-changed={SECRET}");
    println!("cargo:rerun-if-env-changed=BACKITUP_ONEDRIVE_CLIENT_ID");
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../secrets/google-client.json");
    if !file.is_file() {
        return;
    }
    println!("cargo:rerun-if-changed={}", file.display());
    if std::env::var(ID).is_ok_and(|value| !value.is_empty()) {
        return;
    }
    let client = std::fs::read(&file)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let field = |name: &str| client.as_ref()?.get("installed")?.get(name)?.as_str();
    match (field("client_id"), field("client_secret")) {
        (Some(id), Some(secret)) => {
            println!("cargo:rustc-env={ID}={id}");
            println!("cargo:rustc-env={SECRET}={secret}");
        }
        _ => println!("cargo:warning=secrets/google-client.json is not a desktop app key file"),
    }
}
