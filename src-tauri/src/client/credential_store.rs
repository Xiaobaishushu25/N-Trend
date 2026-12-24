use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

const KEYRING_SERVICE: &str = "ntrend_client";

const KEYRING_USER: &str = "device_token";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthRecord {
    pub server_url: String,
    pub device_id: String,
    pub device_token: String,
    pub device_role: String,
    pub device_name: String,
}

impl Default for AuthRecord {
    fn default() -> Self {
        Self {
            server_url: "http://127.0.0.1:8081".to_string(),
            device_id: String::new(),
            device_token: String::new(),
            device_role: "pc_admin".to_string(),
            device_name: "Desktop PC".to_string(),
        }
    }
}

pub struct CredentialStore {
    auth_file_path: PathBuf,
    record: RwLock<AuthRecord>,
}

impl CredentialStore {
    #[cfg(test)]
    pub(super) fn fixture(server_url: &str) -> Self {
        Self {
            auth_file_path: PathBuf::new(),
            record: RwLock::new(AuthRecord {
                server_url: server_url.to_string(),
                device_token: "fixture-only".into(),
                ..Default::default()
            }),
        }
    }

    pub fn new(data_dir: &Path) -> Self {
        let auth_file_path = data_dir.join("client_auth.json");
        let mut record = AuthRecord::default();

        // 1. Try reading from file first
        if let Ok(content) = std::fs::read_to_string(&auth_file_path) {
            if let Ok(saved) = serde_json::from_str::<AuthRecord>(&content) {
                record = saved;
            }
        }

        // 2. Try loading token from OS Keyring (preferred for token security)
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
            if let Ok(secret) = entry.get_password() {
                if !secret.trim().is_empty() {
                    record.device_token = secret;
                }
            }
        }

        Self {
            auth_file_path,
            record: RwLock::new(record),
        }
    }

    pub fn reload_from_disk(&self) {
        if let Ok(content) = std::fs::read_to_string(&self.auth_file_path) {
            if let Ok(saved) = serde_json::from_str::<AuthRecord>(&content) {
                *self.record.write().unwrap() = saved;
            }
        }
    }

    pub fn get_record(&self) -> AuthRecord {
        self.reload_from_disk();
        self.record.read().unwrap().clone()
    }

    pub fn get_token(&self) -> String {
        self.record.read().unwrap().device_token.clone()
    }

    pub fn get_server_url(&self) -> String {
        self.record.read().unwrap().server_url.clone()
    }

    pub fn get_device_id(&self) -> String {
        self.record.read().unwrap().device_id.clone()
    }

    pub fn update_auth(&self, mut record: AuthRecord) -> Result<(), String> {
        record.server_url = super::endpoint::validate(&record.server_url)?;
        // 1. Try saving token to OS Keyring
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
            if record.device_token.is_empty() {
                let _ = entry.delete_password();
            } else {
                let _ = entry.set_password(&record.device_token);
            }
        }

        // 2. Save record to client_auth.json file
        let json = serde_json::to_string_pretty(&record).map_err(|e| e.to_string())?;
        std::fs::write(&self.auth_file_path, json).map_err(|e| e.to_string())?;

        // 3. Update memory
        *self.record.write().unwrap() = record;
        Ok(())
    }

    pub fn clear_token(&self) -> Result<(), String> {
        let mut rec = self.get_record();
        rec.device_token.clear();
        self.update_auth(rec)
    }
}

/// Opt-in operator check. Use the configured host only, never a caller-supplied
/// destination. No token is printed, persisted or sent to the legacy origin.
#[cfg(all(test, windows))]
#[tokio::test]
#[ignore = "requires the operator's configured PC and live TLS endpoint"]
async fn live_https_wss_read_only() {
    use super::{endpoint, RemoteApiClient};
    use std::sync::Arc;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let dir = PathBuf::from(std::env::var_os("APPDATA").unwrap()).join("com.ntrend.app");
    let store = Arc::new(CredentialStore::new(&dir));
    let original = reqwest::Url::parse(&store.get_server_url()).unwrap();
    let host = original.host_str().unwrap();
    assert_eq!(host, std::env::var("NTREND_VERIFIED_TLS_HOST").unwrap());
    let origin = format!("https://{host}");
    store.record.write().unwrap().server_url = origin.clone();
    let client = RemoteApiClient::new(store.clone());
    assert!(
        client.get_meta().await.is_ok(),
        "HTTPS meta or peer version failed"
    );
    assert!(!store.get_token().is_empty(), "No paired device");
    assert!(
        client.get_server_status().await.is_ok(),
        "HTTPS authenticated status failed"
    );
    let mut req = endpoint::websocket(&origin)
        .unwrap()
        .into_client_request()
        .unwrap();
    let headers = req.headers_mut();
    headers.insert(
        "Authorization",
        format!("Bearer {}", store.get_token()).parse().unwrap(),
    );
    headers.insert(
        n_protocol::version::RELEASE_HEADER,
        n_protocol::CURRENT_SERVER_VERSION.parse().unwrap(),
    );
    headers.insert(
        n_protocol::version::API_HEADER,
        n_protocol::API_VERSION.parse().unwrap(),
    );
    headers.insert("X-Ntrend-Trader-Scoped", "1".parse().unwrap());
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        tokio_tungstenite::connect_async(req),
    )
    .await
    .unwrap();
    let Ok((mut ws, response)) = result else {
        panic!("WSS handshake failed")
    };
    assert_eq!(response.status().as_u16(), 101);
    assert_eq!(
        response.headers()[n_protocol::version::RELEASE_HEADER],
        n_protocol::CURRENT_SERVER_VERSION
    );
    let _ = ws.close(None).await;
}
